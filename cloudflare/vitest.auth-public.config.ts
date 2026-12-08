import { cloudflareTest } from '@cloudflare/vitest-plugin';
import { defineConfig } from 'vitest/config';

export default defineConfig({
  test: { include: ['test/hosted-auth-public.worker.ts', 'test/mesh.worker.ts'] },
  plugins: [cloudflareTest({
    wrangler: { configPath: './wrangler.jsonc' },
    miniflare: { bindings: {
      EVERETT_ISSUER: 'https://everett.test',
      EVERETT_PUBLIC_HOSTS: 'https://everett.test,https://relay.everett.test',
      AUTH_GITHUB_ID: 'synthetic-client',
      AUTH_GITHUB_SECRET: 'synthetic-test-value-only',
      EVERETT_OWNER_GITHUB_ID: '282002453',
      EVERETT_OWNER_GITHUB_LOGIN: 'raitoxlol',
      EVERETT_ENROLLMENT: 'public',
      EVERETT_OAUTH_REDIRECT_URIS: 'https://chatgpt.com/connector_platform_oauth_redirect',
      EVERETT_OAUTH_RESOURCES: 'https://gateway.example/mcp,https://everett.test/mcp',
      EVERETT_MCP_DEVICE_KEY: '23'.repeat(32),
      EVERETT_OAUTH_CLIENT_IDS: 'https://chatgpt.com/oauth/client.json',
      EVERETT_OAUTH_INTROSPECTION_SECRET: 'synthetic-introspection-test-value-only',
    } },
  })],
});
