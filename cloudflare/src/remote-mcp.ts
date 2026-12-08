import { chacha20poly1305 } from '@noble/ciphers/chacha';
import { ed25519, x25519 } from '@noble/curves/ed25519';
import { hkdf } from '@noble/hashes/hkdf';
import { sha256 } from '@noble/hashes/sha256';
import { z } from 'zod';
import { boundedText } from './http-body';
import type { Env } from './index';
import { aadBytes, bytes, deviceBytes, deviceSchema, encode, envelopeBytes, envelopeSchema, fingerprint, hexString, namespace, RelayError, type Envelope, type Principal } from './protocol';

const empty = z.strictObject({});
const cursor = z.string().regex(/^[0-9]{1,16}$/).optional();
const target = z.string().regex(/^id:[A-Za-z0-9_.-]{1,160}\/[A-Za-z0-9_.-]{1,128}\/[A-Za-z0-9_.-]{1,128}$/);
const tools = {
  whoami: { description: 'Read the authenticated account and connection identity.', schema: empty },
  directory: { description: 'List exposed sessions in this account.', schema: z.strictObject({ cursor }) },
  card: { description: 'Read the card for an exposed target in this account.', schema: z.strictObject({ target }) },
  identity: { description: 'Read the identity and relay address of this connection.', schema: empty },
  inbox: { description: 'Read pending messages addressed to this connection.', schema: z.strictObject({ cursor }) },
  send: { description: 'Queue a message to an exposed session in this account.', schema: z.strictObject({ to: target, text: z.string().trim().min(1).max(16000).refine(value => new TextEncoder().encode(value).length <= 16000) }) },
};
const rpcSchema = z.object({
  jsonrpc: z.literal('2.0'), id: z.union([z.string(), z.number().int()]).optional(),
  method: z.string(), params: z.record(z.string(), z.unknown()).optional(),
});
const currentVersion = '2026-07-28';
const legacyVersions = ['2025-11-25', '2025-06-18', '2025-03-26'];
const supported = [currentVersion, ...legacyVersions];
const serverInfo = { name: 'everett', version: '1.0.0' };
const sendTarget = (value: string) => value.slice(3).split('/');
const json = (body: unknown, status = 200, headers: Record<string, string> = {}) =>
  Response.json(body, { status, headers: { 'Cache-Control': 'no-store', ...headers } });
const limited = () => json({ error: 'rate_limit' }, 429, { 'Retry-After': '60' });
const encoder = new TextEncoder();
const relayDomain = encoder.encode('everett-relay-v2');
const deviceDomain = encoder.encode('everett-mcp-device-v1');

function cipher(shared: Uint8Array, envelope: Envelope) {
  const aad = aadBytes(envelope);
  return chacha20poly1305(hkdf(sha256, shared, relayDomain, aad, 32), bytes(envelope.nonce), aad);
}

function mcpDevice(principal: Principal, deviceKey: string) {
  const owner = namespace(principal);
  const key = bytes(deviceKey);
  const signing = hkdf(sha256, key, deviceDomain, encode([owner, principal.agentId, 'sign']), 32);
  const encryption = hkdf(sha256, key, deviceDomain, encode([owner, principal.agentId, 'encrypt']), 32);
  const device = {
    owner, deviceId: principal.agentId, signingKey: hexString(ed25519.getPublicKey(signing)),
    encryptionKey: hexString(x25519.getPublicKey(encryption)), signature: '',
  };
  device.signature = hexString(ed25519.sign(deviceBytes(device), signing));

  return { device, signing, encryption };
}

export async function provisionMcpInbox(env: Pick<Env, 'OWNERS' | 'EVERETT_MCP_DEVICE_KEY'>, principal: Principal) {
  const key = env.EVERETT_MCP_DEVICE_KEY;
  if (!key || !/^[0-9a-f]{64}$/.test(key)) throw new RelayError('mcp_unconfigured', 503);
  const { device } = mcpDevice(principal, key);
  const stub = env.OWNERS.get(env.OWNERS.idFromName(device.owner));
  const operations = [
    ['register', { device }],
    ['exposeSession', { session: principal.agentId, harness: 'mcp', card: 'Hosted MCP inbox' }],
  ] as const;
  for (const [operation, input] of operations) {
    const result = await stub.relay(principal, operation, input);
    try {
      if (!result.ok) throw new RelayError(result.error, result.status);
    } finally { result[Symbol.dispose](); }
  }
}

async function callTool(name: string, args: unknown, env: Env, principal: Principal, deviceKey: string) {
  const owner = namespace(principal);
  const stub = env.OWNERS.get(env.OWNERS.idFromName(owner));
  const relay = async (op: Parameters<typeof stub.relay>[1], input: unknown) => {
    const result = await stub.relay(principal, op, input);
    try {
      if (!result.ok) throw new RelayError(result.error, result.status);
      return result.value;
    } finally { result[Symbol.dispose](); }
  };
  const { device, signing, encryption } = mcpDevice(principal, deviceKey);

  async function cardFor(agent: string, harness: string, session: string) {
    const card = await stub.remoteMcpCard(principal, agent, harness, session);
    if (!card) throw new RelayError('target_not_found', 404);
    return card;
  }

  switch (name) {
    case 'whoami':
      tools.whoami.schema.parse(args);
      return relay('whoami', {});
    case 'identity':
      tools.identity.schema.parse(args);
      return { owner, deviceId: principal.agentId, address: `id:${principal.agentId}/mcp/${principal.agentId}` };
    case 'directory': {
      const input = tools.directory.schema.parse(args);
      return relay('sessionDirectory', input);
    }
    case 'card': {
      const input = tools.card.schema.parse(args);
      const [agent, harness, session] = sendTarget(input.target);
      return cardFor(agent, harness, session);
    }
    case 'inbox': {
      const input = tools.inbox.schema.parse(args);
      const page = z.object({
        envelopes: z.array(z.object({ envelope: envelopeSchema, trust: z.string() })),
        isDone: z.boolean(), continueCursor: z.string(),
      }).parse(await relay('pending', { deviceId: principal.agentId, ...input }));
      const messages = page.envelopes.filter(({ envelope }) => envelope.owner === owner).map(({ envelope }) => {
        try {
          const shared = x25519.getSharedSecret(encryption, bytes(envelope.ephemeralKey));
          const payload: unknown = JSON.parse(new TextDecoder().decode(cipher(shared, envelope).decrypt(bytes(envelope.ciphertext))));
          return { messageId: envelope.messageId, fromDevice: envelope.fromDevice, createdAt: envelope.createdAt, payload };
        } catch {
          return { messageId: envelope.messageId, error: 'unreadable_message' };
        }
      });
      return { messages, isDone: page.isDone, continueCursor: page.continueCursor };
    }
    case 'send': {
      const { to, text } = tools.send.schema.parse(args);
      const [agent, harness, session] = sendTarget(to);
      if (harness === 'hermes') throw new RelayError('registered_inbox_required', 400);
      await cardFor(agent, harness, session);
      const recipient = deviceSchema.parse(await relay('device', { deviceId: agent }));
      const ephemeral = crypto.getRandomValues(new Uint8Array(32));
      const now = Date.now(), id = crypto.randomUUID();
      const envelope: Envelope = {
        owner, recipientOwner: owner, grantId: null, fromDevice: principal.agentId, toDevice: agent,
        messageId: id, idempotencyKey: id, parent: null, hop: 1, createdAt: now, expiresAt: now + 86_400_000,
        senderFingerprint: fingerprint(device), recipientFingerprint: fingerprint(recipient),
        ephemeralKey: hexString(x25519.getPublicKey(ephemeral)), nonce: hexString(crypto.getRandomValues(new Uint8Array(12))),
        ciphertext: '', signature: '',
      };
      const payload = { kind: 'inbox', session, harness, text, from: principal.agentId, from_harness: 'mcp',
        from_card: '', reply_to: '', hops: 1, external_untrusted: true };
      envelope.ciphertext = hexString(cipher(x25519.getSharedSecret(ephemeral, bytes(recipient.encryptionKey)), envelope).encrypt(encode(payload)));
      envelope.signature = hexString(ed25519.sign(envelopeBytes(envelope), signing));
      return relay('enqueue', { envelope });
    }
    default: throw new RelayError('unknown_tool', 400);
  }
}

export async function remoteMcp(request: Request, env: Env): Promise<Response> {
  const url = new URL(request.url), issuer = env.EVERETT_ISSUER, deviceKey = env.EVERETT_MCP_DEVICE_KEY;
  if (!issuer || url.origin !== issuer || !env.AUTH_STATE || !deviceKey || !/^[0-9a-f]{64}$/.test(deviceKey)) {
    return json({ error: 'not_found' }, 404);
  }
  const resource = `${issuer}/mcp`, metadata = `${issuer}/.well-known/oauth-protected-resource/mcp`;
  if (!env.EVERETT_OAUTH_RESOURCES?.split(',').some(value => value.trim() === resource)) return json({ error: 'not_found' }, 404);
  if (url.pathname !== '/mcp') {
    if (request.method !== 'GET') return json({ error: 'method_not_allowed' }, 405, { Allow: 'GET' });
    return json({ resource, authorization_servers: [issuer], scopes_supported: ['everett'], bearer_methods_supported: ['header'] });
  }
  const origin = request.headers.get('Origin');
  if (origin !== null && origin !== issuer) return json({ error: 'origin_denied' }, 403);
  const token = request.headers.get('Authorization')?.match(/^Bearer (eva_[a-f0-9]{64})$/i)?.[1];
  const unauthorized = () => json({ error: 'invalid_token' }, 401, {
    'WWW-Authenticate': `Bearer resource_metadata="${metadata}", scope="everett"${token ? ', error="invalid_token"' : ''}`,
  });
  if (!token) return unauthorized();
  try {
    const auth = env.AUTH_STATE.get(env.AUTH_STATE.idFromName(issuer));
    const result = await auth.authenticateMcp(token, resource);
    let principal: Principal;
    try {
      if (result.kind === 'denied') return unauthorized();
      if (result.kind === 'limited') return limited();
      principal = result.principal;
    } finally { result[Symbol.dispose](); }
    if (request.method !== 'POST') return json({ error: 'method_not_allowed' }, 405, { Allow: 'POST' });
    if (request.headers.get('Content-Type')?.split(';')[0].trim().toLowerCase() !== 'application/json') return json({ error: 'json_required' }, 415);
    const accept = request.headers.get('Accept')?.toLowerCase() ?? '';
    if (!accept.split(',').some(type => ['application/json', 'application/*', '*/*'].includes(type.split(';')[0].trim()))) return json({ error: 'not_acceptable' }, 406);
    const headerVersion = request.headers.get('MCP-Protocol-Version');
    const error = (code: number, message: string, id: string | number | null = null, status = 200) =>
      json({ jsonrpc: '2.0', id, error: { code, message } }, status);
    let raw: unknown;
    try { raw = JSON.parse(await boundedText(request.body, 150000, 5000)); }
    catch (e) {
      if (e instanceof RelayError) return json({ error: e.code }, e.status);
      return error(-32700, 'Parse error', null, 400);
    }
    const parsed = rpcSchema.safeParse(raw);
    if (!parsed.success) return error(-32600, 'Invalid Request', null, 400);
    const { id, method, params = {} } = parsed.data;
    const meta = z.record(z.string(), z.unknown()).safeParse(params._meta);
    const bodyVersion = meta.data?.['io.modelcontextprotocol/protocolVersion'];
    const requestedVersion = typeof bodyVersion === 'string' ? bodyVersion : headerVersion;
    if (requestedVersion && !supported.includes(requestedVersion)) {
      return json({ jsonrpc: '2.0', id: id ?? null, error: { code: -32022, message: 'Unsupported protocol version',
        data: { supported, requested: requestedVersion } } }, 400);
    }
    const modern = headerVersion === currentVersion || bodyVersion === currentVersion;
    if (modern) {
      const rawName = request.headers.get('Mcp-Name');
      let name = rawName;
      if (rawName?.startsWith('=?base64?') && rawName.endsWith('?=')) {
        try { name = atob(rawName.slice(9, -2)); }
        catch { return error(-32020, 'Invalid Mcp-Name', id ?? null, 400); }
      }
      if (headerVersion !== currentVersion || bodyVersion !== currentVersion || request.headers.get('Mcp-Method') !== method ||
          (method === 'tools/call' && (!name || name !== params.name))) {
        return error(-32020, 'Header mismatch', id ?? null, 400);
      }
    }
    if (id === undefined) {
      if (!method.startsWith('notifications/')) return error(-32600, 'Missing request id', null, 400);
      return new Response(null, { status: 202, headers: { 'Cache-Control': 'no-store' } });
    }
    const reply = (value: Record<string, unknown>) => json({ jsonrpc: '2.0', id, result: modern ? {
      resultType: 'complete', ...value, _meta: { 'io.modelcontextprotocol/serverInfo': serverInfo },
    } : value });
    switch (method) {
      case 'server/discover':
        if (!modern) return error(-32601, 'Method not found', id, 404);
        return reply({ supportedVersions: supported, capabilities: { tools: {} } });
      case 'initialize': {
        if (modern) return error(-32601, 'Method not found', id, 404);
        const requested = params.protocolVersion;
        if (typeof requested !== 'string') return error(-32602, 'Invalid protocolVersion', id);
        return reply({ protocolVersion: legacyVersions.includes(requested) ? requested : '2025-11-25',
          capabilities: { tools: {} }, serverInfo });
      }
      case 'ping': return reply({});
      case 'tools/list':
        return reply({ tools: Object.entries(tools).map(([name, tool]) => ({
          name, description: tool.description, inputSchema: z.toJSONSchema(tool.schema, { io: 'input' }),
          annotations: { readOnlyHint: name !== 'send', destructiveHint: false, openWorldHint: false },
        })) });
      case 'tools/call': {
        if (typeof params.name !== 'string' || !Object.hasOwn(tools, params.name)) return error(-32602, 'Unknown tool', id);
        try {
          const value = await callTool(params.name, params.arguments ?? {}, env, principal, deviceKey);
          return reply({ content: [{ type: 'text', text: JSON.stringify(value) }], structuredContent: { result: value } });
        } catch (e) {
          if (e instanceof RelayError && e.status === 429) return limited();
          const message = e instanceof RelayError ? e.code : e instanceof z.ZodError ? 'invalid_arguments' : 'tool_unavailable';
          return reply({ isError: true, content: [{ type: 'text', text: message }] });
        }
      }
      default: return error(-32601, 'Method not found', id, 404);
    }
  } catch {
    return json({ error: 'service_unavailable' }, 503);
  }
}
