import { remoteMcp } from './remote-mcp';
import { ZodError, z } from 'zod';
import { bindingVerifier, type PrincipalVerifier } from './auth';
import { boundedText } from './http-body';
import { namespace, operations, principalSchema, RelayError, type Operation, type RelayResult } from './protocol';
import { OwnerRelay } from './owner-relay';
import { HostedAuth } from './hosted-auth';
import { AddressDirectory } from './address-directory';
import { deviceName, hostedAuthPaths } from './hosted-config';
export { OwnerRelay, HostedAuth, AddressDirectory };
export interface Env {
  OWNERS: DurableObjectNamespace<OwnerRelay>;
  ADDRESSES?: DurableObjectNamespace<AddressDirectory>;
  AUTHENTICATOR?: Fetcher;
  AUTH_STATE?: DurableObjectNamespace<HostedAuth>;
  EVERETT_ISSUER?: string;
  EVERETT_MCP_DEVICE_KEY?: string;
  EVERETT_OAUTH_RESOURCES?: string;
  EVERETT_PUBLIC_HOSTS?: string;
}

function hostedVerifier(env: Env): PrincipalVerifier {
  if (!env.EVERETT_ISSUER || !env.AUTH_STATE) return bindingVerifier(env.AUTHENTICATOR);
  return { async verify(request) {
    const bearer = request.headers.get('Authorization');
    if (!bearer || !/^Bearer evt_[0-9a-f]{64}$/.test(bearer)) throw new RelayError('invalid_token', 401);
    const auth = env.AUTH_STATE!.get(env.AUTH_STATE!.idFromName(env.EVERETT_ISSUER!));
    const principal = await auth.authenticateRelayToken(bearer.slice(7));
    if (!principal) throw new RelayError('invalid_token', 401);
    return principal;
  } };
}

function relayFailure(result: Extract<RelayResult, { ok: false }>, env: Env): Response {
  const revoked = env.AUTH_STATE && env.EVERETT_ISSUER && result.error === 'credential_or_membership_revoked';
  return Response.json({ error: revoked ? 'invalid_token' : result.error }, {
    status: revoked ? 401 : result.status, headers: { 'Cache-Control': 'no-store' },
  });
}

async function relayRequest(request: Request, env: Env, verifier: PrincipalVerifier = hostedVerifier(env)): Promise<Response> {
  const url = new URL(request.url);
  if (url.pathname === '/mcp' || url.pathname === '/.well-known/oauth-protected-resource' || url.pathname === '/.well-known/oauth-protected-resource/mcp') return remoteMcp(request, env);
  if (request.method === 'GET' && url.pathname === '/health') return Response.json({ backend: 'cloudflare', status: env.AUTHENTICATOR || env.EVERETT_ISSUER ? 'configuration-present' : 'authentication-unconfigured' });
  if (hostedAuthPaths(url.pathname)) {
    if (!env.EVERETT_ISSUER || !env.AUTH_STATE) return Response.json({ error: 'authentication_unconfigured' }, { status: 503, headers: { 'Cache-Control': 'no-store' } });
    return env.AUTH_STATE.get(env.AUTH_STATE.idFromName(env.EVERETT_ISSUER)).fetch(new Request(request, { redirect: 'manual' }));
  }
  const op = url.pathname.match(/^\/v2\/relay\/([A-Za-z]+)$/)?.[1];
  const metadata = op === 'deviceLabels' || op === 'renameDevice';
  const watching = op === 'watch';
  if (!op || (!watching && !metadata && !operations.includes(op as Operation))) return Response.json({ error: 'not_found' }, { status: 404 });
  const method = watching ? 'GET' : 'POST';
  if (request.method !== method) return Response.json({ error: 'method_not_allowed' }, { status: 405, headers: { Allow: method } });
  try {
    const p = principalSchema.parse(await verifier.verify(request));
    if (p.expiresAt <= Date.now()) throw new RelayError('invalid_token', 401);
    if (watching) {
      if (request.headers.get('Upgrade')?.toLowerCase() !== 'websocket') throw new RelayError('websocket_required', 426);
      const stub = env.OWNERS.get(env.OWNERS.idFromName(namespace(p)));
      return stub.fetch(new Request('https://everett.internal/watch', { headers: {
        Upgrade: 'websocket', 'X-Everett-Principal': encodeURIComponent(JSON.stringify(p)),
      } }));
    }
    if (!request.headers.get('Content-Type')?.startsWith('application/json')) throw new RelayError('json_required', 415);
    const args: unknown = JSON.parse(await boundedText(request.body, 150000, 5000));
    const stub = env.OWNERS.get(env.OWNERS.idFromName(namespace(p)));
    if (metadata) {
      if (!env.AUTH_STATE || !env.EVERETT_ISSUER) throw new RelayError('metadata_unavailable', 404);
      const name = op === 'renameDevice'
        ? z.strictObject({ name: deviceName }).parse(args).name
        : (z.strictObject({}).parse(args), undefined);
      const auth = env.AUTH_STATE.get(env.AUTH_STATE.idFromName(env.EVERETT_ISSUER));
      const result = await auth.relayDeviceLabels(p, name);
      if (!result.ok) return relayFailure(result, env);
      return Response.json({ result: result.value }, { headers: { 'Cache-Control': 'no-store' } });
    }
    const result = await stub.relay(p, op as Operation, args);
    if (!result.ok) return relayFailure(result, env);
    return Response.json({ result: result.value }, { headers: { 'Cache-Control': 'no-store' } });
  } catch (error) {
    const known = error instanceof RelayError;
    const validation = error instanceof ZodError || error instanceof SyntaxError || error instanceof TypeError;
    return Response.json({ error: known ? error.code : validation ? 'invalid_request' : 'service_unavailable' }, {
      status: known ? error.status : validation ? 400 : 503,
      headers: { 'Cache-Control': 'no-store' },
    });
  }
}

// The deadline bounds client-visible failures, including a stalled authenticator
// or Durable Object RPC. It does not cancel a mutation already accepted by a DO.
export async function handleRequest(request: Request, env: Env, verifier: PrincipalVerifier = hostedVerifier(env)): Promise<Response> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      relayRequest(request, env, verifier),
      new Promise<Response>(resolve => {
        timer = setTimeout(() => resolve(Response.json({ error: 'request_timeout', outcome: 'unconfirmed', retry: 'reconcile_before_retry' }, {
          status: 504, headers: { 'Cache-Control': 'no-store' },
        })), 10000);
      }),
    ]);
  } finally { clearTimeout(timer); }
}
export default {
  fetch(request: Request, env: Env) { return handleRequest(request, env); },
} satisfies ExportedHandler<Env>;
