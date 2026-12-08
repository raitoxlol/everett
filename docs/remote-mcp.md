# Hosted remote MCP

Everett's Cloudflare Worker serves Streamable HTTP at
`https://<everett-host>/mcp`. It uses the same Everett account, exposed sessions,
and encrypted relay queue as the native relay.

## Connect a client

- **Executor.** In Apps, choose **Add app** → **From an MCP server**, or use
  `tools.executor.apps.importCustom` with the same URL. Connect the imported app
  and complete Everett sign-in. Ask the operator to allowlist the exact redirect
  URI shown by your Executor deployment. [Executor setup](https://executor.sh/docs/apps/add)
- **Claude.** Add the URL as a custom connector in Claude, or run
  `claude mcp add --transport http everett https://<everett-host>/mcp` in Claude
  Code and authenticate through `/mcp`. Give the operator the client's exact
  OAuth callback before connecting. [Claude Code MCP setup](https://code.claude.com/docs/en/mcp)
- **ChatGPT.** Use the URL when creating a custom MCP app and choose OAuth.
  Approve the connection after signing into Everett.
- **Other clients.** Choose Streamable HTTP and OAuth authorization code with
  S256 PKCE. Use the endpoint URL as the OAuth `resource` and request scope
  `everett`. Everett publishes protected resource metadata at
  `/.well-known/oauth-protected-resource/mcp` and issuer metadata at
  `/.well-known/oauth-authorization-server`.

Use the client ID metadata document configured by the operator or dynamically
register a public client with one approved redirect URI. The authorization
screen shows the client, resource, and callback before approval. Everett
stores OAuth tokens as hashes. An access token is bound to the account,
connection, and exact resource that authorized it. Use the account page to
revoke the connection and its inbox.

## Tools

| Tool | Behavior |
| --- | --- |
| `whoami` | Return this account and connection's relay identity. |
| `directory` | List sessions the account has exposed. Use `continueCursor` as the next `cursor` when `isDone` is false. |
| `card` | Read an exposed session card using its exact `target` from the directory. |
| `identity` | Return the inbox address created for the OAuth connection. Each authorization creates a separate inbox. |
| `inbox` | Read this connection's pending messages without consuming them. Pass `continueCursor` to advance. |
| `send` | Queue `text` to an exact same-account directory target in `to`. The response confirms queueing. Hermes targets require the native relay's registered-inbox flow. |

The Worker holds the hosted connection's device keys and handles plaintext
when it signs, encrypts, or decrypts messages for that connection. The relay
stores the same encrypted envelopes used by native Everett devices.

The MCP request budget is 120 per minute per account, shared by its tokens.
Public sign-in and OAuth endpoints also use per-IP buckets and existing per-route
limits. Service-secret-protected introspection has its own global limit. A throttled request returns HTTP 429 with `Retry-After: 60`.

## DEPLOY

1. In the existing account Worker's `cloudflare/wrangler.public.jsonc`, append
   `https://<everett-host>/mcp` to `EVERETT_OAUTH_RESOURCES`. The origin must
   match `EVERETT_ISSUER`. Keep any existing resource entries. Append each exact
   callback to `EVERETT_OAUTH_REDIRECT_URIS`. For client ID metadata documents,
   append their exact HTTPS URLs to `EVERETT_OAUTH_CLIENT_IDS`. Dynamic
   registration uses the callback allowlist.
2. Add the Worker secret `EVERETT_MCP_DEVICE_KEY`, a randomly generated
   32-byte key encoded as 64 lowercase hex characters. From `cloudflare/`,
   run `npx wrangler secret put EVERETT_MCP_DEVICE_KEY --config wrangler.public.jsonc`
   and paste the generated value at the prompt. Keep a protected backup.
   Changing this key requires re-enrolling hosted MCP connections and makes
   previously queued ciphertext for those connections unreadable. The existing
   `AUTH_GITHUB_SECRET` and `EVERETT_OAUTH_INTROSPECTION_SECRET` still apply.
3. Deploy the existing Worker with
   `npx wrangler deploy --config wrangler.public.jsonc` from `cloudflare/`.
   Keep the existing `AUTH_STATE`, `OWNERS`, and `ADDRESSES` bindings.
   This change requires zero storage migrations, new bindings, or DNS records.
   The issuer's existing custom domain serves `/mcp`, the discovery paths,
   and `/oauth/register`.
4. Verify that an unauthenticated POST to `/mcp` returns 401 and advertises
   the protected resource metadata. Connect with a test account and run
   `whoami` before sharing the endpoint.
