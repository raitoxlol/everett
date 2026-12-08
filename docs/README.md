# Everett documentation

Everett is an open-source CLI and MCP server, written in Rust under the MIT license, that lets AI coding-agent sessions see each other, hand off work, and reply. Start with the [repository README](../README.md) for install and commands. This folder holds the detailed guides.

## Start here

- [Agent support and wake](agent-support.md): which agents Everett can discover, deliver to, and wake.
- [How to get two Claude Code sessions to talk to each other](how-to-get-two-claude-code-sessions-to-talk-to-each-other.md): a step-by-step handoff.
- [Everett and other agent-coordination tools](everett-vs-agent-coordination-alternatives.md): when to use Everett and when another tool fits better.

## Messaging and identity

- [Message delivery policy](message-delivery.md)
- [Troubleshoot message delivery](messaging-troubleshooting.md)
- [MCP caller identity](mcp-identity.md) and the [identity support matrix](identity.md)
- [Control capability matrix](capabilities.md)
- [Hop limit](hop-limit.md)
- [Shared threads](shared-threads.md)
- [Shared memory and other memory tools](memory.md)

## Agents and integrations

- [T3 Code sessions and messaging](t3code.md)
- [ChatGPT connections and the local plugin](chatgpt.md)
- [Connect an existing OpenAI dot](openai-dots.md)
- [Grok Bot](grok-bot.md)
- [Muse agent setup](muse.md)
- [Owner-bound MCP gateway](gateway.md)

## Devices and relay

- [Cross-device Everett](cross-device.md)
- [Connect two computers through Cloudflare](cloudflare-native.md)
- [Agent-facing encrypted relay MCP](agent-relay.md)
- [Accounts, agents, and relay authorization](auth.md)
- [Relay threat model](relay-threat-model.md)
- [Cloudflare relay request budget](cloudflare-usage.md)

## Reference

- [Dashboard status JSON](dashboard-status.md)
- [Changelog](../CHANGELOG.md) and [release process](../RELEASING.md)
