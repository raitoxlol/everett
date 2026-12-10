# Everett brand guidelines

[`BRAND.md`](../BRAND.md) at the repo root is the source of truth for positioning, voice, logo, color, type, layout, and image templates. When this file disagrees with it, `BRAND.md` wins. This file keeps the asset index and the accuracy checks for public copy. [`brand.json`](brand.json) is the machine-readable copy of the tokens.

## Canonical lock (do not regenerate)

- **Mark:** `M6` Many-Worlds Horizon Balloon ([`assets/everett-mark.svg`](assets/everett-mark.svg)). Reuse the path data as is. Only fill color, size, and placement change.
- **Type:** **Sora** 700 for display and the wordmark, **Geist** 400/500 for text, **Geist Mono** 400 for commands, paths, and kickers. All self-hosted, all SIL OFL 1.1.
- **Color:** ink `#0E0C0B`, paper `#F3EEE5`, bone `#EDE6DC`, signal `#FF5A1F`. Support tokens and rules are in `BRAND.md` section 4.

## 1. Brand basics

- **Name:** `Everett` in prose, headings, and the lockup; `everett` only in CLI contexts and code. Named after physicist Hugh Everett III (many-worlds): every coding-agent session branches from the same origin with its own history.
- **Tagline:** Let your agents talk to each other.
- **Positioning:** see `BRAND.md` section 1. Reuse the paragraph as is.

## 2. Accuracy checks

Check product copy against these facts before publishing. They keep the copy true. They are not marketing lines.

1. **Supported harnesses:** name only what [`docs/agent-support.md`](../docs/agent-support.md) verifies. Hark compatibility is unverified.
2. **Routing:** local term matching runs offline with zero keys. Recency breaks score ties. Jev (`typesafe.ai`) is optional. `ASK` returns candidates and sends nothing.
3. **Delivery receipts:** `queued` records an inbox write, `delivered` records device ingress or consumption, `claimed` records pickup, and `replied` records a reply linked by `reply_to`. Task completion is separate. "Active" in `everett ls` and `everett dashboard` is a process and recency check (file changed in the last 10 minutes), separate from a live heartbeat.
4. **Accounts:** local CLI commands, local stdio MCP tools, and SSH peers work signed out. The Cloudflare relay requires a verified account. Releases up to 2.6.1 require sign-in for every MCP tool call. See [Accounts](../README.md#accounts).
5. **Verified proof only:** publish zero invented customer logos, unmeasured speed claims, or cross-owner relay grants. Link to [`docs/agent-support.md`](../docs/agent-support.md) and [`docs/relay-threat-model.md`](../docs/relay-threat-model.md).

## 3. Visual tokens

### Color

| Token | Hex | Role |
| --- | --- | --- |
| `ink` | `#0E0C0B` | Dark canvas. Text on paper. |
| `paper` | `#F3EEE5` | Light canvas. |
| `bone` | `#EDE6DC` | Text and mark on ink. |
| `signal` | `#FF5A1F` | The one accent. Ink text on Signal fills. |
| `ink-2` / `bone-2` | `#5E5751` / `#A39A8F` | Secondary text on paper / on ink. |
| `rule-paper` / `rule-ink` | `#D9D0C3` / `#2A2522` | 1px rules. |
| `oxide` | `#A84716` | Signal as text or link on paper only. |
| `ok` / `alert` | `#216B4C` / `#A1382F` | Product status, always with a text label. |

Retired: momo `#F596AA`, orange-bright `#D97236`, oxide `#B64F1A` (fails AA on paper), inks `#1D211F` and `#141517`.

### Type

| Role | Family | File |
| --- | --- | --- |
| Display | Sora 700 | [`assets/fonts/Sora-var.woff2`](assets/fonts/Sora-var.woff2) ([OFL](assets/fonts/Sora-OFL.txt)) |
| Text | Geist 400, 500 | `site/assets/fonts/Geist-var.woff2` (`site/assets/fonts/OFL.txt`) |
| Mono | Geist Mono 400 | `site/assets/fonts/GeistMono-400.woff2` |

The local dashboard (`everett dashboard`) fetches no remote fonts. It uses the platform sans and mono and maps to the same scale. See [`DESIGN.md`](../DESIGN.md).

### Mark geometry

`M6` is built on an `R=43` circle at `(64, 60)` on a `128x128` grid. An upper dome (`y=54`) sits over a `108x7` horizon bar (`y=62..69`) and a connected `S`-flow reflection (`7`-unit middle bar, `8`-unit gaps) wrapping `60°` around the circle into a soft balloon apex (`r=5.5`). 2 closed analytical paths, zero strokes.

## 4. Asset index (`brand/assets/`)

| File | Purpose |
| --- | --- |
| [`everett-mark.svg`](assets/everett-mark.svg) | Canonical `currentColor` mark (`128x128`). |
| [`everett-mark-black.svg`](assets/everett-mark-black.svg) / [`everett-mark-white.svg`](assets/everett-mark-white.svg) | Static monochrome marks. |
| [`everett-mark-sun-light.svg`](assets/everett-mark-sun-light.svg) / [`everett-mark-sun-dark.svg`](assets/everett-mark-sun-dark.svg) | Two-tone marks. Use the dark one on ink. |
| [`everett-favicon-dark.svg`](assets/everett-favicon-dark.svg) / [`light`](assets/everett-favicon-light.svg) / [`sun`](assets/everett-favicon-sun.svg) | App icon and favicon tiles (`128x128`, `rx=28`). |
| [`everett-lockup-light.svg`](assets/everett-lockup-light.svg) / [`everett-lockup-dark.svg`](assets/everett-lockup-dark.svg) | Mark + outlined `Everett` wordmark (`325x112`). Light is ink, dark is bone. |
| [`everett-hero-light.svg`](assets/everett-hero-light.svg) / [`everett-hero-dark.svg`](assets/everett-hero-dark.svg) | Retired README header tiles (`1120x320`). The README header now uses the transparent lockups above. |
| [`everett-og-card.png`](assets/everett-og-card.png) | `1200x630` social card, rendered from [`templates/social-card.html`](templates/social-card.html). |
| [`everett-release-2.6.1.png`](assets/everett-release-2.6.1.png) | `1200x630` release card, rendered from [`templates/release-card.html`](templates/release-card.html). |
| [`brand-family-sheet.png`](assets/brand-family-sheet.png) | Earlier family sheet (`brand-family-sheet.html` source). Predates `BRAND.md`. |
| [`fonts/Sora-var.woff2`](assets/fonts/Sora-var.woff2) / [`Sora-OFL.txt`](assets/fonts/Sora-OFL.txt) | Self-hosted Sora variable font and license. |

Render cards with `node brand/templates/render.mjs` (see the script header for options).
