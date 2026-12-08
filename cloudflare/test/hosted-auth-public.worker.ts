import { env as bindings, exports as workerExports } from 'cloudflare:workers';
import { evictDurableObject, reset, runInDurableObject } from 'cloudflare:test';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { sha256 } from '@noble/hashes/sha256';
import { namespace, deviceBytes, hexString, type Identity } from '../src/protocol';
import { ed25519, x25519 } from '@noble/curves/ed25519';
import type { Env } from '../src/index';
import { hostedConfig, requireOAuth } from '../src/hosted-config';

const issuer = 'https://everett.test';
const relayHost = 'https://relay.everett.test';
const env = bindings as unknown as Env;
const fetchOn = (origin: string, path: string, init?: RequestInit) => workerExports.default.fetch(new Request(origin + path, { ...init, redirect: 'manual' }));
const fetchWorker = (path: string, init?: RequestInit) => fetchOn(issuer, path, init);
const json = (body: unknown): RequestInit => ({ method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
const form = (body: Record<string, string>): RequestInit => ({ method: 'POST', headers: { 'Content-Type': 'application/x-www-form-urlencoded' }, body: new URLSearchParams(body).toString() });

class Browser {
  cookies = new Map<string, string>();
  constructor(readonly origin = issuer) {}
  async request(path: string, init: RequestInit = {}) {
    const headers = new Headers(init.headers);
    headers.set('Cookie', [...this.cookies].map(([k, v]) => `${k}=${v}`).join('; '));
    if (init.method === 'POST') headers.set('Origin', this.origin);
    const response = await fetchOn(this.origin, path, { ...init, headers });
    for (const cookie of response.headers.getAll('Set-Cookie')) {
      const pair = cookie.split(';', 1)[0], at = pair.indexOf('=');
      this.cookies.set(pair.slice(0, at), pair.slice(at + 1));
    }
    return response;
  }
  async login(returnTo = '/enroll', userId = 282002453, login = 'raitoxlol') {
    providerUser = { id: userId, login };
    const start = await this.request('/auth/github?return_to=' + encodeURIComponent(returnTo));
    const github = new URL(start.headers.get('Location')!);
    expect(github.origin).toBe('https://github.com');
    return this.request('/auth/callback/github?' + new URLSearchParams({ state: github.searchParams.get('state')!, code: 'synthetic-code', iss: 'https://github.com/login/oauth' }));
  }
  async csrf(path = '/enroll') {
    const response = await this.request(path);
    const token = (await response.text()).match(/name=["']csrf["'][^>]*value=["']([^"']+)["']/)?.[1];
    expect(Boolean(token)).toBe(true);
    return token!;
  }
}

let providerUser = { id: 282002453, login: 'raitoxlol' };
beforeEach(() => {
  providerUser = { id: 282002453, login: 'raitoxlol' };
  vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
    const request = new Request(input, init), url = new URL(request.url);
    if (url.href === 'https://github.com/login/oauth/access_token' && request.method === 'POST') {
      const body = new TextDecoder().decode(await request.arrayBuffer());
      expect(body).toContain(encodeURIComponent(`${issuer}/auth/callback/github`));
      expect(body).not.toContain(relayHost);
      return Response.json({ access_token: 'synthetic-provider-response-only', token_type: 'bearer' });
    }
    if (url.href === 'https://api.github.com/user' && request.method === 'GET') return Response.json(providerUser);
    if (url.href === 'https://chatgpt.com/oauth/client.json') return Response.json({ client_id: 'https://chatgpt.com/oauth/client.json', redirect_uris: ['https://chatgpt.com/connector_platform_oauth_redirect'], token_endpoint_auth_method: 'none' });
    throw new Error('unexpected outbound provider request');
  });
});
afterEach(async () => { vi.restoreAllMocks(); await reset(); });

const ALICE = { id: 70001, login: 'alice-dev' }, BOB = { id: 70002, login: 'bob-dev' };
const loginAs = (user: { id: number; login: string }) => { const b = new Browser(); return b.login('/enroll', user.id, user.login).then(() => b); };

async function begin(name = 'public-device') {
  const response = await fetchWorker('/v2/auth/device', json({ name }));
  expect(response.status).toBe(200);
  return await response.json() as { device_code: string; user_code: string; verification_uri_complete: string };
}
async function approve(browser: Browser, userCode: string) {
  const csrf = await browser.csrf('/enroll?code=' + userCode);
  return browser.request('/enroll/decision', form({ csrf, user_code: userCode, decision: 'approve' }));
}
async function poll(deviceCode: string) {
  const response = await fetchWorker('/v2/auth/poll', json({ device_code: deviceCode }));
  return { status: response.status, body: await response.json() as { state: string; token?: string; agent_id?: string; owner?: string } };
}
async function nativeCall(token: string, operation: string, args: unknown = {}) {
  const init = json(args), headers = new Headers(init.headers);
  headers.set('Authorization', 'Bearer ' + token);
  return fetchWorker('/v2/relay/' + operation, { ...init, headers });
}
const whoami = async (token: string) => (await (await nativeCall(token, 'whoami')).json() as { result: { owner: string; deviceId: string; role: string } }).result;

const oauthClient = 'https://chatgpt.com/oauth/client.json';
const oauthRedirect = 'https://chatgpt.com/connector_platform_oauth_redirect';
const oauthResource = 'https://gateway.example/mcp';
const challenge = (verifier: string) => btoa(String.fromCharCode(...sha256(new TextEncoder().encode(verifier)))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
async function authorize(browser: Browser, verifier = 'v'.repeat(64), resource = oauthResource, clientId = oauthClient) {
  const params = new URLSearchParams({ client_id: clientId, redirect_uri: oauthRedirect, resource, response_type: 'code', scope: 'everett', code_challenge_method: 'S256', code_challenge: challenge(verifier), state: 'synthetic-client-state' });
  const response = await browser.request('/oauth/authorize?' + params);
  expect([302, 303]).includes(response.status);
  return new URL(response.headers.get('Location')!, issuer);
}

describe('ChatGPT OAuth compatibility', () => {
  it.each([
    { name: 'legacy public client', metadata: { token_endpoint_auth_method: 'none' }, status: 302 },
    { name: 'current ChatGPT client', metadata: { token_endpoint_auth_method: 'private_key_jwt', token_endpoint_auth_methods_supported: ['none', 'private_key_jwt'] }, status: 302 },
    { name: 'private-only client', metadata: { token_endpoint_auth_method: 'private_key_jwt', token_endpoint_auth_methods_supported: ['private_key_jwt'] }, status: 400 },
    { name: 'malformed methods', metadata: { token_endpoint_auth_method: 'none', token_endpoint_auth_methods_supported: 'none' }, status: 400 },
  ])('handles $name with the locale hint', async ({ metadata, status }) => {
    vi.mocked(globalThis.fetch).mockImplementationOnce(async () => Response.json({ client_id: oauthClient, redirect_uris: [oauthRedirect], ...metadata }));
    const params = new URLSearchParams({ client_id: oauthClient, redirect_uri: oauthRedirect, resource: oauthResource, response_type: 'code', scope: 'everett', code_challenge_method: 'S256', code_challenge: challenge('v'.repeat(64)), state: 'compatibility-test', ui_locales: 'en-US' });
    const response = await fetchWorker('/oauth/authorize?' + params);
    expect(response.status).toBe(status);
    if (status === 302) expect(new URL(response.headers.get('Location')!).pathname).toBe('/enroll');
    else expect(await response.json()).toEqual({ error: 'invalid_client' });
  });
});

describe('Public enrollment: account isolation', () => {
  it('lists owner-scoped advisory device labels and renames only the caller', async () => {
    const alice = await loginAs(ALICE), bob = await loginAs(BOB);
    const a = await begin('alice-nuc'), a2 = await begin('alice-nuc'), b = await begin('private-bob');
    await approve(alice, a.user_code); await approve(alice, a2.user_code); await approve(bob, b.user_code);
    const pa = (await poll(a.device_code)).body, pa2 = (await poll(a2.device_code)).body, pb = (await poll(b.device_code)).body;
    const signing = new Uint8Array(32).fill(17), encryption = new Uint8Array(32).fill(18);
    const bundle = { owner: pa.owner!, deviceId: pa.agent_id!, signingKey: hexString(ed25519.getPublicKey(signing)), encryptionKey: hexString(x25519.getPublicKey(encryption)), signature: '' };
    bundle.signature = hexString(ed25519.sign(deviceBytes(bundle), signing));
    expect((await nativeCall(pa.token!, 'register', { device: bundle })).status).toBe(200);
    const signedBefore = await (await nativeCall(pa.token!, 'devices')).json();
    const response = await nativeCall(pa.token!, 'deviceLabels');
    expect(response.status).toBe(200);
    const labels = (await response.json() as { result: { labels: Record<string, string> } }).result.labels;
    expect(labels).toEqual({ [pa.agent_id!]: 'alice-nuc', [pa2.agent_id!]: 'alice-nuc' });
    expect(JSON.stringify(labels)).not.toContain(pb.agent_id!);
    expect((await nativeCall(pa.token!, 'renameDevice', { name: 'renamed-nuc', deviceId: pb.agent_id })).status).toBe(400);
    expect((await nativeCall(pa.token!, 'renameDevice', { name: '\u001b[31m' })).status).toBe(400);
    expect((await nativeCall(pa.token!, 'renameDevice', { name: 'renamed-nuc' })).status).toBe(200);
    const updated = await (await nativeCall(pa2.token!, 'deviceLabels')).json() as { result: { labels: Record<string, string> } };
    expect(updated.result.labels[pa.agent_id!]).toBe('renamed-nuc');
    expect(updated.result.labels[pa2.agent_id!]).toBe('alice-nuc');
    expect(await (await nativeCall(pa.token!, 'devices')).json()).toEqual(signedBefore);
    expect(signedBefore).toEqual({ result: [bundle] });
    const stub = env.AUTH_STATE!.get(env.AUTH_STATE!.idFromName(issuer));
    await evictDurableObject(stub);
    expect(JSON.stringify(await (await nativeCall(pb.token!, 'deviceLabels')).json())).not.toContain('renamed-nuc');
    expect(JSON.stringify(await (await nativeCall(pa.token!, 'deviceLabels')).json())).toContain('renamed-nuc');
    await runInDurableObject(stub, (_i, state) => { state.storage.sql.exec('DELETE FROM hosted_agents WHERE agent_id=?', pa2.agent_id!); });
    expect(JSON.stringify(await (await nativeCall(pa.token!, 'deviceLabels')).json())).not.toContain(pa2.agent_id!);
    expect((await nativeCall(pa2.token!, 'deviceLabels')).status).toBe(401);
    await alice.request('/enroll/revoke', form({ csrf: await alice.csrf(), agent_id: pa.agent_id! }));
    expect((await nativeCall(pa.token!, 'deviceLabels')).status).toBe(401);
    expect(JSON.stringify(await (await nativeCall(pa2.token!, 'deviceLabels')).json())).not.toContain('renamed-nuc');
  });

  it('batches 64 active labels, excludes relay revocations and preserves RPC error status', async () => {
    const alice = await loginAs(ALICE), pending = await begin('caller');
    await approve(alice, pending.user_code);
    const pa = (await poll(pending.device_code)).body;
    const identity = { issuer, subject: `github:${ALICE.id}`, org: null };
    const relay = env.OWNERS.get(env.OWNERS.idFromName(namespace(identity)));
    const auth = env.AUTH_STATE!.get(env.AUTH_STATE!.idFromName(issuer));
    const ids: string[] = [];
    for (let i = 0; i < 63; i++) {
      const enrolled = await relay.enroll(identity, 'admin', crypto.randomUUID());
      if (!enrolled.ok) throw new Error(enrolled.error);
      ids.push(enrolled.value.deviceId);
    }
    await runInDurableObject(auth, (_i, state) => {
      for (const id of ids) state.storage.sql.exec('INSERT INTO hosted_agents VALUES(?,?,?,?,?,?)', id, 'duplicate name', 'device', Date.now(), 0, identity.subject);
      state.storage.sql.exec('INSERT INTO hosted_agents VALUES(?,?,?,?,?,?)', 'legacy-unbound', 'must-not-leak', 'device', Date.now(), 0, null);
    });
    const listed = await (await nativeCall(pa.token!, 'deviceLabels')).json() as { result: { labels: Record<string, string> } };
    expect(Object.keys(listed.result.labels)).toHaveLength(64);
    expect(JSON.stringify(listed)).not.toContain('must-not-leak');
    expect(await relay.revokeCredential(identity, ids[0])).toBe(true);
    const after = await (await nativeCall(pa.token!, 'deviceLabels')).json() as { result: { labels: Record<string, string> } };
    expect(Object.keys(after.result.labels)).toHaveLength(63);
    expect(after.result.labels[ids[0]]).toBeUndefined();
    const now = Date.now();
    vi.setSystemTime(now);
    try {
      for (let i = 0; i < 30; i++) expect((await nativeCall(pa.token!, 'renameDevice', { name: 'caller' })).status).toBe(200);
      expect((await nativeCall(pa.token!, 'renameDevice', { name: 'caller' })).status).toBe(429);
      vi.setSystemTime(now + 60_000);
      expect((await nativeCall(pa.token!, 'renameDevice', { name: 'caller' })).status).toBe(200);
    } finally {
      vi.useRealTimers();
    }
  });

  it('returns labels beyond 256 enrollments for a registered relay device', async () => {
    const alice = await loginAs(ALICE), pending = await begin('caller');
    await approve(alice, pending.user_code);
    const pa = (await poll(pending.device_code)).body;
    const identity: Identity = { issuer, subject: `github:${ALICE.id}`, org: null };
    const relay = env.OWNERS.get(env.OWNERS.idFromName(namespace(identity)));
    const auth = env.AUTH_STATE!.get(env.AUTH_STATE!.idFromName(issuer));
    const ids: string[] = [];
    for (let i = 0; i < 300; i++) {
      const enrolled = await relay.enroll(identity, 'admin', crypto.randomUUID());
      if (!enrolled.ok) throw new Error(enrolled.error);
      ids.push(enrolled.value.deviceId);
    }
    await runInDurableObject(auth, (_i, state) => {
      for (const id of ids) state.storage.sql.exec('INSERT INTO hosted_agents VALUES(?,?,?,?,?,?)', id, 'duplicate name', 'device', Date.now(), 0, identity.subject);
    });
    const lastId = [...ids].sort().at(-1)!;
    const signing = new Uint8Array(32).fill(17), encryption = new Uint8Array(32).fill(18);
    const bundle = { owner: pa.owner!, deviceId: lastId, signingKey: hexString(ed25519.getPublicKey(signing)), encryptionKey: hexString(x25519.getPublicKey(encryption)), signature: '' };
    bundle.signature = hexString(ed25519.sign(deviceBytes(bundle), signing));
    await runInDurableObject(relay, (_i, state) => {
      state.storage.sql.exec('INSERT INTO devices VALUES(?,?)', lastId, JSON.stringify(bundle));
    });
    const response = await nativeCall(pa.token!, 'deviceLabels');
    expect(response.status).toBe(200);
    const result = await response.json() as { result: { labels: Record<string, string>; complete: boolean } };
    expect(result.result.labels[lastId]).toBe('duplicate name');
    expect(result.result.complete).toBe(true);
    expect(Object.keys(result.result.labels)).toHaveLength(301);
    expect(await relay.revokeCredential(identity, lastId)).toBe(true);
    const after = await (await nativeCall(pa.token!, 'deviceLabels')).json() as { result: { labels: Record<string, string>; complete: boolean } };
    expect(after.result.labels[lastId]).toBeUndefined();
    expect(after.result.complete).toBe(true);
    expect(Object.keys(after.result.labels)).toHaveLength(300);
  });

  it('marks device labels incomplete above the hosted owner enrollment bound', async () => {
    const alice = await loginAs(ALICE), pending = await begin('caller');
    await approve(alice, pending.user_code);
    const pa = (await poll(pending.device_code)).body;
    const identity: Identity = { issuer, subject: `github:${ALICE.id}`, org: null };
    const relay = env.OWNERS.get(env.OWNERS.idFromName(namespace(identity)));
    const auth = env.AUTH_STATE!.get(env.AUTH_STATE!.idFromName(issuer));
    const ids = Array.from({ length: 2048 }, (_, i) => `overflow-${i.toString().padStart(4, '0')}`);
    await runInDurableObject(relay, (_i, state) => {
      for (const id of ids) state.storage.sql.exec('INSERT INTO credentials VALUES(?,?,?)', id, identity.subject, 'active');
    });
    await runInDurableObject(auth, (_i, state) => {
      for (const id of ids) state.storage.sql.exec('INSERT INTO hosted_agents VALUES(?,?,?,?,?,?)', id, 'duplicate name', 'device', Date.now(), 0, identity.subject);
    });
    const response = await nativeCall(pa.token!, 'deviceLabels');
    expect(response.status).toBe(200);
    const result = await response.json() as { result: { labels: Record<string, string>; complete: boolean } };
    expect(result.result.complete).toBe(false);
    expect(Object.keys(result.result.labels)).toHaveLength(2048);
  });

  it('lets two GitHub users approve their own devices into separate relay namespaces', async () => {
    const alice = await loginAs(ALICE), bob = await loginAs(BOB);
    const aDevice = await begin('alice-laptop'), bDevice = await begin('bob-desktop');
    expect((await approve(alice, aDevice.user_code)).status).toBe(303);
    expect((await approve(bob, bDevice.user_code)).status).toBe(303);
    const aPoll = await poll(aDevice.device_code), bPoll = await poll(bDevice.device_code);
    expect(aPoll.body.state).toBe('approved'); expect(bPoll.body.state).toBe('approved');
    expect(aPoll.body.owner).not.toBe(bPoll.body.owner);
    const aWho = await whoami(aPoll.body.token!), bWho = await whoami(bPoll.body.token!);
    expect(aWho.owner).toBe(namespace({ issuer, subject: `github:${ALICE.id}`, org: null }));
    expect(bWho.owner).toBe(namespace({ issuer, subject: `github:${BOB.id}`, org: null }));
  });

  it('hides a claimed request and its credentials from other accounts', async () => {
    const alice = await loginAs(ALICE), bob = await loginAs(BOB);
    const device = await begin('alice-laptop');
    expect((await approve(alice, device.user_code)).status).toBe(303);
    const { body } = await poll(device.device_code);

    const foreign = await (await bob.request('/enroll?code=' + device.user_code)).text();
    expect(foreign).not.toContain('alice-laptop');
    expect(foreign).not.toContain(body.agent_id!);
    expect((await approve(bob, device.user_code)).status).toBeGreaterThanOrEqual(400);

    const bobsList = await (await bob.request('/enroll')).text();
    expect(bobsList).not.toContain(body.agent_id!);
    const revoke = await bob.request('/enroll/revoke', form({ csrf: await bob.csrf(), agent_id: body.agent_id! }));
    expect(revoke.status).toBe(404);
    expect((await nativeCall(body.token!, 'whoami')).status).toBe(200);
  });

  it('binds an unclaimed code to whichever verified account approves it', async () => {
    const [alice, bob] = await Promise.all([loginAs(ALICE), loginAs(BOB)]);
    const device = await begin('shared-code');
    expect((await approve(bob, device.user_code)).status).toBe(303);
    expect((await approve(alice, device.user_code)).status).toBeGreaterThanOrEqual(400);
    const { body } = await poll(device.device_code);
    expect(body.owner).toBe(namespace({ issuer, subject: `github:${BOB.id}`, org: null }));
  });

  it('stays idempotent under repeated same-account approval and polling', async () => {
    const alice = await loginAs(ALICE);
    const device = await begin('retry-laptop');
    expect((await approve(alice, device.user_code)).status).toBe(303);
    const first = await poll(device.device_code), second = await poll(device.device_code);
    expect(first.body.state).toBe('approved');
    expect(second.body.state).toBe('consumed');
    expect(second.body.token).toBeUndefined();
  });

  it('keeps cross-owner relay delivery denied for public accounts', async () => {
    const alice = await loginAs(ALICE);
    const device = await begin('alice-laptop');
    expect((await approve(alice, device.user_code)).status).toBe(303);
    const { body } = await poll(device.device_code);
    const who = await whoami(body.token!);
    const envelope = {
      owner: who.owner, recipientOwner: 'other-namespace', grantId: null,
      fromDevice: who.deviceId, toDevice: 'agent-foreign', messageId: 'm1', idempotencyKey: 'k1',
      parent: null, hop: 1, createdAt: Date.now(), expiresAt: Date.now() + 60000,
      senderFingerprint: '0'.repeat(64), recipientFingerprint: '0'.repeat(64),
      ephemeralKey: '0'.repeat(64), nonce: '0'.repeat(24), ciphertext: 'ab'.repeat(48), signature: '0'.repeat(128),
    };
    const denied = await (await nativeCall(body.token!, 'enqueue', { envelope })).json() as { error?: string };
    expect(denied.error).toBe('cross_owner_not_supported');
  });

  it('backfills decided legacy rows to the owner and leaves live pending rows claimable', async () => {
    const stub = env.AUTH_STATE!.get(env.AUTH_STATE!.idFromName(issuer));
    await runInDurableObject(stub, (_i, state) => {
      state.storage.sql.exec("INSERT INTO device_requests VALUES('legacy-poll','LEGACYCODE123','legacy-device','approved','agent-legacy','legacy-event',? ,0,NULL,NULL)", Date.now() + 600000);
      state.storage.sql.exec("INSERT INTO device_requests VALUES('live-poll','LIVECODE1234','live-device','pending',NULL,'live-event',? ,0,NULL,NULL)", Date.now() + 600000);
      state.storage.sql.exec("DELETE FROM meta WHERE key='schema_version'");
    });
    await evictDurableObject(stub);
    await runInDurableObject(stub, (_i, state) => {
      const decided = state.storage.sql.exec<{ account: string | null }>("SELECT account FROM device_requests WHERE poll_hash='legacy-poll'").one();
      const live = state.storage.sql.exec<{ account: string | null }>("SELECT account FROM device_requests WHERE poll_hash='live-poll'").one();
      expect(decided.account).toBe('github:282002453');
      expect(live.account).toBeNull();
      expect(state.storage.sql.exec<{ value: string }>("SELECT value FROM meta WHERE key='schema_version'").one().value).toBe('1');
    });
  });
});

describe('Public enrollment: shared-cap isolation', () => {
  it('counts cancelled device requests against the per-requester live-row cap', async () => {
    for (let i = 0; i < 8; i++) {
      const device = await begin('flood-' + i);
      const cancelled = await fetchWorker('/v2/auth/cancel', json({ device_code: device.device_code }));
      expect(cancelled.status).toBe(200);
    }
    const ninth = await fetchWorker('/v2/auth/device', json({ name: 'one-too-many' }));
    expect(ninth.status).toBe(429);
  });

  it('caps anonymous GitHub sign-in starts per requester below the global queue', async () => {
    for (let i = 0; i < 5; i++) {
      const start = await new Browser().request('/auth/github?return_to=' + encodeURIComponent('/enroll'));
      expect([302, 303]).includes(start.status);
    }
    const sixth = await new Browser().request('/auth/github?return_to=' + encodeURIComponent('/enroll'));
    expect(sixth.status).toBe(429);
  });

  it('lets a stamped approving request finish enrollment without re-running quota', async () => {
    const alice = await loginAs(ALICE);
    const device = await begin('resume-device');
    const stub = env.AUTH_STATE!.get(env.AUTH_STATE!.idFromName(issuer));
    await runInDurableObject(stub, (_i, state) => {
      state.storage.sql.exec("UPDATE device_requests SET state='approving',account=? WHERE user_code=?", `github:${ALICE.id}`, device.user_code);
    });
    expect((await approve(alice, device.user_code)).status).toBe(303);
    const { body } = await poll(device.device_code);
    expect(body.state).toBe('approved');
    expect(body.owner).toBe(namespace({ issuer, subject: `github:${ALICE.id}`, org: null }));
  });

  it('counts stranded approving claims against the account credential cap', async () => {
    const alice = await loginAs(ALICE), bob = await loginAs(BOB);
    const stub = env.AUTH_STATE!.get(env.AUTH_STATE!.idFromName(issuer));
    await runInDurableObject(stub, (_i, state) => {
      for (let i = 0; i < 63; i++) state.storage.sql.exec("INSERT INTO hosted_agents(agent_id,name,kind,created_at,revoked,account) VALUES(?,?,?,?,0,?)", `agent-${i}`, 'n', 'device', Date.now(), `github:${ALICE.id}`);
      state.storage.sql.exec("INSERT INTO device_requests(poll_hash,user_code,name,state,agent_id,event_id,expires_at,last_poll,account,requester_hash) VALUES('stranded-poll','STRANDEDCODE','stranded','approving',NULL,'stranded-event',?,0,?,NULL)", Date.now() + 600000, `github:${ALICE.id}`);
    });
    const blocked = await begin('cap-check-alice');
    expect((await approve(alice, blocked.user_code)).status).toBe(429);
    const bobs = await begin('cap-check-bob');
    expect((await approve(bob, bobs.user_code)).status).toBe(303);
  });

  it('shows no request details when a foreign account opens a claimed OAuth consent page', async () => {
    const alice = await loginAs(ALICE), bob = await loginAs(BOB);
    const location = await authorize(alice);
    const csrf = await alice.csrf(location.pathname + location.search);
    const approved = await alice.request('/oauth/consent', form({ csrf, request_id: location.searchParams.get('request')!, decision: 'approve', name: 'alice-agent' }));
    expect(approved.status).toBe(303);

    const foreignPage = await bob.request(location.pathname + location.search);
    expect(foreignPage.status).toBe(403);
    const foreignHtml = await foreignPage.text();
    expect(foreignHtml).not.toContain('alice-agent');
    expect(foreignHtml).not.toContain('/oauth/consent');
    const foreignConsent = await bob.request('/oauth/consent', form({ csrf: await bob.csrf('/enroll'), request_id: location.searchParams.get('request')!, decision: 'approve', name: 'stolen' }));
    expect(foreignConsent.status).toBeGreaterThanOrEqual(400);
  });

  it('keeps public account namespaces on the issuer when enrollment uses the relay host', async () => {
    const pending = await (await fetchOn(relayHost, '/v2/auth/device', json({ name: 'relay-alice' }))).json() as { device_code: string; user_code: string };
    const relay = new Browser(relayHost);
    const start = await relay.request('/auth/github?return_to=' + encodeURIComponent('/enroll?code=' + pending.user_code));
    expect(start.status).toBe(302);
    const handoff = new URL(start.headers.get('Location')!);
    expect(handoff.origin).toBe(issuer);
    expect(handoff.searchParams.get('return_to')).toBe('/enroll?code=' + pending.user_code);
    providerUser = { id: ALICE.id, login: ALICE.login };
    const alice = new Browser(issuer);
    const github = await alice.request(handoff.pathname + handoff.search);
    expect(new URL(github.headers.get('Location')!).searchParams.get('redirect_uri')).toBe(`${issuer}/auth/callback/github`);
    const done = await alice.request('/auth/callback/github?' + new URLSearchParams({ state: new URL(github.headers.get('Location')!).searchParams.get('state')!, code: 'synthetic-code', iss: 'https://github.com/login/oauth' }));
    expect(new URL(done.headers.get('Location')!, issuer).origin).toBe(issuer);
    expect((await alice.request('/enroll/decision', form({ csrf: await alice.csrf('/enroll?code=' + pending.user_code), user_code: pending.user_code, decision: 'approve' }))).status).toBe(303);
    const body = (await poll(pending.device_code)).body;
    expect(body.owner).toBe(namespace({ issuer, subject: `github:${ALICE.id}`, org: null }));
    expect((await whoami(body.token!)).owner).toBe(body.owner);
  });
});

it('deferred cleanup permits fresh public device login with a backlog', async () => {
  const auth = env.AUTH_STATE!.get(env.AUTH_STATE!.idFromName(issuer));
  await runInDurableObject(auth, (_, state) => {
    for (let i = 0; i < 100; i++) {
      state.storage.sql.exec("INSERT INTO device_requests(poll_hash,user_code,name,state,event_id,expires_at,last_poll) VALUES(?,?,?,'pending',?,0,0)", `backlog${i}`, `backlog${i}`, 'fixture', `backlog${i}`);
    }
    for (let i = 0; i < 1200; i++) {
      state.storage.sql.exec("INSERT INTO oauth_tokens VALUES(?,'access','fixture',0,0)", `backlog${i}`);
    }
  });
  const remaining = () => runInDurableObject(auth, (_, state) =>
    state.storage.sql.exec<{ n: number }>("SELECT count(*) n FROM oauth_tokens WHERE expires_at=0").one().n);
  for (let i = 0; i < 20; i++) {
    expect((await fetchWorker('/.well-known/oauth-authorization-server')).status).toBe(200);
  }
  expect(await remaining()).toBe(1200);
  const device = await begin();
  expect(await remaining()).toBe(944);
  const browser = await loginAs(ALICE);
  expect((await approve(browser, device.user_code)).status).toBe(303);
  const result = await poll(device.device_code);
  expect(result.body.state).toBe('approved');
  expect((await whoami(result.body.token!)).deviceId).toBe(result.body.agent_id);
  expect(await remaining()).toBe(0);
});

it('expiry sweeps read index entries, not live rows', async () => {
  const auth = env.AUTH_STATE!.get(env.AUTH_STATE!.idFromName(issuer));
  const reads = await runInDurableObject(auth, (_, state) => {
    const sql = state.storage.sql, now = Date.now(), live = now + 600000;
    for (let i = 0; i < 64; i++) {
      sql.exec('INSERT INTO gh_states VALUES(?,?,?,?)', `live${i}`, 'b', '/', live);
      sql.exec("INSERT INTO device_requests(poll_hash,user_code,name,state,event_id,expires_at,last_poll) VALUES(?,?,?,'pending',?,?,0)", `live${i}`, `live${i}`, 'fixture', `live${i}`, live);
      sql.exec("INSERT INTO auth_codes VALUES(?,?,?,?,?,?,?,?,0)", `live${i}`, `live${i}`, 'a', 'c', 'r', 'res', 'ch', live);
    }
    let total = 0;
    for (const table of ['gh_states', 'device_requests', 'auth_codes']) {
      const cursor = sql.exec(`DELETE FROM ${table} WHERE rowid IN(SELECT rowid FROM ${table} WHERE expires_at<=? LIMIT 128)`, now);
      cursor.toArray();
      total += cursor.rowsRead;
    }
    return total;
  });
  // Without expires_at indexes each sweep scans all 64 live rows (192 total).
  expect(reads).toBeLessThanOrEqual(6);
});

it('per-account token quota uses indexes instead of scanning every oauth_tokens row', async () => {
  const auth = env.AUTH_STATE!.get(env.AUTH_STATE!.idFromName(issuer));
  const result = await runInDurableObject(auth, (_, state) => {
    const sql = state.storage.sql, exp = Date.now() + 3600000;
    sql.exec("INSERT INTO hosted_agents VALUES('ag-a','A','oauth',1,0,'github:1001')");
    sql.exec("INSERT INTO hosted_agents VALUES('ag-b','B','oauth',1,0,'github:1002')");
    sql.exec("INSERT INTO token_families VALUES('fam-a','ag-a','A','c','r',?,0)", exp);
    sql.exec("INSERT INTO token_families VALUES('fam-b','ag-b','B','c','r',?,0)", exp);
    for (let i = 0; i < 200; i++) {
      sql.exec("INSERT INTO oauth_tokens VALUES(?,'refresh','fam-a',?,1)", `ta${i}`, exp);
      sql.exec("INSERT INTO oauth_tokens VALUES(?,'refresh','fam-b',?,1)", `tb${i}`, exp);
    }
    const query = 'SELECT count(*) n FROM oauth_tokens t JOIN token_families f ON t.family_id=f.id JOIN hosted_agents a ON a.agent_id=f.agent_id WHERE a.account=?';
    const plan = sql.exec(`EXPLAIN QUERY PLAN ${query}`, 'github:1001').toArray().map(r => (r as { detail: string }).detail).join(' | ');
    const cursor = sql.exec<{ n: number }>(query, 'github:1001');
    const n = cursor.toArray()[0].n;
    return { n, reads: cursor.rowsRead, plan };
  });
  expect(result.n).toBe(200);
  expect(result.plan).not.toMatch(/\bSCAN\b/);
  expect(result.reads, `plan=${result.plan} reads=${result.reads}`).toBeLessThanOrEqual(210);
});

async function mcpGrant(browser: Browser, resource = issuer + '/mcp', clientId = oauthClient) {
  const consent = await authorize(browser, 'v'.repeat(64), resource, clientId);
  const page = consent.pathname + consent.search;
  const approval = await browser.request('/oauth/consent', form({
    csrf: await browser.csrf(page), request_id: consent.searchParams.get('request')!, decision: 'approve',
  }));
  expect(approval.status).toBe(303);
  const code = new URL(approval.headers.get('Location')!).searchParams.get('code')!;
  const token = await fetchWorker('/oauth/token', form({
    grant_type: 'authorization_code', code, code_verifier: 'v'.repeat(64),
    client_id: clientId, redirect_uri: oauthRedirect, resource,
  }));
  expect(token.status).toBe(200);
  return (await token.json() as { access_token: string }).access_token;
}

async function mcpPost(token: string | undefined, method: string, params = {}, id: number | null = 1, headers?: HeadersInit) {
  const init = new Headers(headers);
  init.set('Content-Type', 'application/json');
  init.set('Accept', 'application/json, text/event-stream');
  if (token) init.set('Authorization', 'Bearer ' + token);
  return fetchWorker('/mcp', { method: 'POST', headers: init,
    body: JSON.stringify({ jsonrpc: '2.0', method, params, ...(id === null ? {} : { id }) }) });
}

const mcpTool = async (token: string, name: string, args = {}) =>
  await (await mcpPost(token, 'tools/call', { name, arguments: args })).json() as {
    result: { isError?: boolean; structuredContent: { result: unknown }; content: { text: string }[] };
  };

describe('Hosted remote MCP', () => {
  it('discovers OAuth and completes legacy and current Streamable HTTP exchanges', async () => {
    const missing = await mcpPost(undefined, 'initialize');
    expect(missing.status).toBe(401);
    expect(missing.headers.get('WWW-Authenticate')).toContain('/.well-known/oauth-protected-resource/mcp');
    const metadata = await fetchWorker('/.well-known/oauth-protected-resource/mcp');
    expect(await metadata.json()).toMatchObject({ resource: issuer + '/mcp', authorization_servers: [issuer] });
    expect((await fetchWorker('/.well-known/oauth-authorization-server')).status).toBe(200);
    const token = await mcpGrant(await loginAs(ALICE));
    const init = await mcpPost(token, 'initialize', { protocolVersion: '2025-11-25' });
    expect(await init.json()).toMatchObject({ result: { protocolVersion: '2025-11-25', capabilities: { tools: {} } } });
    expect((await mcpPost(token, 'notifications/initialized', {}, null)).status).toBe(202);
    const version = '2026-07-28';
    const params = { _meta: { 'io.modelcontextprotocol/protocolVersion': version } };
    const discovered = await mcpPost(token, 'server/discover', params, 1, { 'MCP-Protocol-Version': version, 'Mcp-Method': 'server/discover' });
    expect(await discovered.json()).toMatchObject({ result: { supportedVersions: [version, '2025-11-25', '2025-06-18', '2025-03-26'], capabilities: { tools: {} } } });
    const listed = await mcpPost(token, 'tools/list', params, 1, { 'MCP-Protocol-Version': version, 'Mcp-Method': 'tools/list' });
    expect(listed.status).toBe(200);
    const { result } = await listed.json() as { result: { tools: { name: string; annotations: { readOnlyHint: boolean } }[] } };
    expect(result.tools.map(t => [t.name, t.annotations.readOnlyHint])).toEqual([
      ['whoami', true], ['directory', true], ['card', true], ['identity', true], ['inbox', true], ['send', false],
    ]);
    expect((await mcpPost(token, 'tools/list', params, 1, { 'MCP-Protocol-Version': version })).status).toBe(400);
    expect((await mcpPost(token, 'ping', {}, 1, { Origin: 'https://foreign.example' })).status).toBe(403);
  });

  it('enables OAuth with approved callbacks and a hosted resource without metadata clients', () => {
    const config = hostedConfig({ ...bindings, OWNERS: env.OWNERS, EVERETT_OAUTH_CLIENT_IDS: '' });
    expect(config.clients).toEqual([]);
    expect(() => requireOAuth(config)).not.toThrow();
    expect(() => requireOAuth({ ...config, resources: [oauthResource] })).toThrow('oauth_unconfigured');
    expect(() => requireOAuth({ ...config, redirects: [] })).toThrow('oauth_unconfigured');
  });

  it('registers clients for approved callbacks and accepts their PKCE grants', async () => {
    const discovery = await fetchWorker('/.well-known/oauth-authorization-server');
    expect(await discovery.json()).toMatchObject({ registration_endpoint: issuer + '/oauth/register' });
    expect((await fetchWorker('/oauth/register', json({ redirect_uris: ['https://foreign.example/callback'] }))).status).toBe(400);
    const response = await fetchWorker('/oauth/register', json({ redirect_uris: [oauthRedirect], token_endpoint_auth_method: 'none' }));
    expect(response.status).toBe(201);
    const registered = await response.json() as { client_id: string };
    const token = await mcpGrant(await loginAs(ALICE), issuer + '/mcp', registered.client_id);
    expect((await mcpPost(token, 'ping')).status).toBe(200);
  });

  it('rejects invalid, wrong-audience, revoked and expired access tokens', async () => {
    expect((await mcpPost('eva_' + 'f'.repeat(64), 'ping')).status).toBe(401);
    const browser = await loginAs(ALICE);
    const tunnelToken = await mcpGrant(browser, oauthResource);
    expect((await mcpPost(tunnelToken, 'ping')).status).toBe(401);
    const revoked = await mcpGrant(browser);
    expect((await fetchWorker('/oauth/revoke', form({ token: revoked, client_id: oauthClient }))).status).toBe(200);
    expect((await mcpPost(revoked, 'ping')).status).toBe(401);
    const expired = await mcpGrant(browser);
    const auth = env.AUTH_STATE!.get(env.AUTH_STATE!.idFromName(issuer));
    await runInDurableObject(auth, (_instance, state) => {
      state.storage.sql.exec("UPDATE oauth_tokens SET expires_at=0 WHERE kind='access'");
    });
    expect((await mcpPost(expired, 'ping')).status).toBe(401);
  });

  it('runs every tool and keeps cards, destination resolution and inboxes account-bound', async () => {
    const browser = await loginAs(ALICE);
    const alice = await mcpGrant(browser), recipient = await mcpGrant(browser);
    const bob = await mcpGrant(await loginAs(BOB));
    const identity = (await mcpTool(recipient, 'identity')).result.structuredContent.result as { address: string; owner: string; deviceId: string };
    expect((await mcpTool(alice, 'whoami')).result.structuredContent.result).toMatchObject({ owner: identity.owner });
    expect((await mcpTool(bob, 'whoami')).result.structuredContent.result).not.toMatchObject({ owner: identity.owner });
    const directory = (await mcpTool(alice, 'directory')).result.structuredContent.result;
    expect(JSON.stringify(directory)).toContain(identity.address);
    expect(JSON.stringify((await mcpTool(bob, 'directory')).result)).not.toContain(identity.address);
    expect((await mcpTool(alice, 'card', { target: identity.address })).result.structuredContent.result).toMatchObject({ target: identity.address });
    expect((await mcpTool(bob, 'card', { target: identity.address })).result.isError).toBe(true);
    expect((await mcpTool(bob, 'send', { to: identity.address, text: 'foreign message' })).result.isError).toBe(true);
    expect((await mcpTool(alice, 'send', { to: identity.address, text: 'private handoff' })).result.structuredContent.result).toMatchObject({ state: 'queued' });
    expect(JSON.stringify((await mcpTool(recipient, 'inbox')).result)).toContain('private handoff');
    expect(JSON.stringify((await mcpTool(bob, 'inbox')).result)).not.toContain('private handoff');
    expect(JSON.stringify((await mcpTool(alice, 'inbox')).result)).not.toContain('private handoff');
  });

  it('returns Retry-After for per-account and per-IP throttles', async () => {
    const alice = await mcpGrant(await loginAs(ALICE)), bob = await mcpGrant(await loginAs(BOB));
    const auth = env.AUTH_STATE!.get(env.AUTH_STATE!.idFromName(issuer));
    await runInDurableObject(auth, (_instance, state) => {
      const window = Math.floor(Date.now() / 60000);
      state.storage.sql.exec('INSERT INTO auth_rates VALUES(?,?,?)', 'mcp-account:github:70001', window, 120);
      const key = hexString(sha256(new TextEncoder().encode('everett-requester-v1:synthetic-test-value-only:203.0.113.1')));
      state.storage.sql.exec('INSERT INTO auth_rates VALUES(?,?,?)', 'http-auth:' + key, window, 180);
    });
    const limited = await mcpPost(alice, 'ping');
    expect(limited.status).toBe(429);
    expect(limited.headers.get('Retry-After')).toBe('60');
    expect((await mcpPost(bob, 'ping')).status).toBe(200);
    const fromIp = await fetchWorker('/oauth/token', { ...form({}), headers: { 'Content-Type': 'application/x-www-form-urlencoded', 'CF-Connecting-IP': '203.0.113.1' } });
    expect(fromIp.status).toBe(429);
    expect(fromIp.headers.get('Retry-After')).toBe('60');
  });
});
