# Everett brand

One system for every public Everett surface: README, docs site, raitox.tech/everett, social and release cards, and launch graphics. The local dashboard keeps its compact UI rules in [DESIGN.md](DESIGN.md) but uses the same tokens below.

When a file in `brand/` disagrees with this one, this file wins. `brand/brand.json` is the machine-readable copy.

## 1. Positioning

**Tagline (use it word for word):** Let your agents talk to each other.

**What it is (one paragraph, reuse as is):**
Everett is one account across your devices. It gives every agent you run a shared messaging system. Messages ping by default, and the other agent replies in seconds. You see every session, and your agents share memory.

**Works with:** any MCP harness. Name harnesses only where they are verified in `docs/agent-support.md`: Claude Code, Codex, Hermes, Pi, Grok, OMP, Dots, Grok Bot.

**Never say:** "no account", "no sign-in", "inbox" as a feature, "one layer above", "dispatch desk" (internal), or private machine names.

## 2. Voice

- Lead with the action. One idea per sentence. 25 words or fewer.
- First person from Wright where it is personal ("I built Everett so..."). Second person ("your agents") in product copy.
- Literal words. Digits for numbers. Sentence-case headings.
- Honest numbers only. "Replies in seconds" is the public claim. Quote an exact time only with the run that measured it.
- No hype words: seamless, swarm, 10x, hive mind, supercharge, revolutionize, magic.
- No "X, not Y" framing. No em dashes in marketing copy.

| Write | Don't write |
| --- | --- |
| Your agents ping each other. The other one replies in seconds. | Seamless real-time agent-to-agent communication. |
| One account. Every device. Every agent. | No account needed! |
| See every session. | Unlock total visibility into your AI swarm. |

## 3. Logo

The mark is **M6, Many-Worlds Horizon Balloon**. It is locked. Use the files in `brand/assets/`. Never redraw, outline, rotate, add effects to, or recolor it outside the pairs below.

| Ground | Mark | Wordmark |
| --- | --- | --- |
| Ink `#0E0C0B` | Bone, or two-tone (dome and flow in Signal, horizon in Bone): `everett-mark-sun-dark.svg` | Bone |
| Paper `#F3EEE5` | Ink | Ink |
| Signal `#FF5A1F` (app icon only) | Ink | none |

- **Clear space:** one horizon-bar length divided by 4 on every side (about 0.25 x the mark width). Nothing enters it.
- **Minimum size:** mark 16px (favicon tile), 20px inline. Lockup 96px wide.
- **Lockup:** mark left, `Everett` in Sora 600, tracking -0.035em. Mark height = 1.25 x the wordmark cap height. Gap = 0.3 x mark width. Use `everett-lockup-*.svg`.
- **Lowercase `everett`** only in CLI contexts and code.
- One mark per view. Never place the mark inside a decorative box or tile, except the app icon.

## 4. Color

Four colors carry the brand. Signal is the only accent.

| Token | Hex | Role |
| --- | --- | --- |
| `ink` | `#0E0C0B` | Dark canvas. Text on paper. |
| `paper` | `#F3EEE5` | Light canvas. |
| `bone` | `#EDE6DC` | Text and mark on ink. |
| `signal` | `#FF5A1F` | The one accent: primary action fill, live dot, mark dome on ink. |

Support tokens (derived, never used as brand color):

| Token | Hex | Role |
| --- | --- | --- |
| `ink-2` | `#5E5751` | Secondary text on paper (AA). |
| `bone-2` | `#A39A8F` | Secondary text on ink (AA). |
| `rule-paper` | `#D9D0C3` | 1px rules on paper. |
| `rule-ink` | `#2A2522` | 1px rules on ink. |
| `oxide` | `#A84716` | Signal as **text or link** on paper only (5.1:1 on paper; replaces `#B64F1A`, which fails AA at 4.4:1). |
| `ok` / `alert` | `#216B4C` / `#A1382F` | Product status only. Always with a text label. |

Rules:
- One Signal element per view. When the mark is large, the sun dome is that element and the primary button turns bone with ink text. Otherwise Signal goes on the primary action or the live dot.
- Signal covers 10% of a view at most.
- Signal fills take ink text (6.3:1). Never white on Signal.
- No gradients, glows, glass, drop shadows, or a second accent. Momo pink, cyan, blue, and yellow are retired from Everett.

## 5. Type

Three families, all self-hosted, all SIL OFL 1.1.

| Role | Family | Weights | Use |
| --- | --- | --- | --- |
| Display | **Sora** (`brand/assets/fonts/Sora-var.woff2`) | 600 | Wordmark, headlines 28px and up. |
| Text | **Geist** (`site/assets/fonts/Geist-var.woff2`) | 400, 500 | Body, UI, sublines. |
| Mono | **Geist Mono** (`site/assets/fonts/GeistMono-400.woff2`) | 400 | Commands, paths, numbers, kickers. |

Scale (px, fixed steps):

| Step | Size / line height | Family | Tracking |
| --- | --- | --- | --- |
| `display-xl` | 88 / 0.98 | Sora 600 | -0.045em |
| `display` | 64 / 1.02 | Sora 600 | -0.04em |
| `h1` | 40 / 1.08 | Sora 600 | -0.03em |
| `h2` | 28 / 1.15 | Sora 600 | -0.02em |
| `lead` | 20 / 1.5 | Geist 400 | -0.01em |
| `body` | 16 / 1.6 | Geist 400 | 0 |
| `small` | 14 / 1.5 | Geist 400 | 0 |
| `kicker` | 12 / 1.4 | Geist Mono 400, uppercase | 0.08em |

- One display size per view. Hierarchy below it comes from color (ink vs ink-2), never from more sizes.
- Headlines end with a period. Max 2 lines.
- The local dashboard keeps system fonts (no remote fonts) and maps to the same scale.

## 6. Grid and spacing

- 8px base unit. Spacing steps: 4, 8, 16, 24, 32, 48, 64, 96, 128.
- Web: 12 columns, 1200px max content, 24px gutter. Margins 24px (mobile), 48px (tablet), 96px (desktop).
- Section rhythm: 128px between sections on desktop, 64px on mobile.
- Text measure: 64 characters max for body.
- Corners: 10px controls, 16px surfaces, squircle where CSS allows. No pills.
- Separation: 1px rules and space. No cards inside cards.

## 7. Image templates

All images are flat ink or paper. Sources live in `brand/templates/` and render with the bundled fonts.

### Social card (1200 x 630)
- Canvas ink. 72px margins.
- Top left: lockup, 30px mark, all bone.
- Top right: kicker in Geist Mono, bone-2 (`RELEASE 2.6.1`, `GUIDE`, `NEW`).
- Headline: Sora 600, 64px, bone, max 2 lines, left aligned on the baseline grid.
- Optional subline: Geist 24px, bone-2, one line.
- Right: the two-tone mark at 300px. It is the one Signal element.
- Bottom rule (`rule-ink`), then `github.com/raitoxlol/everett` left and one Signal dot with a short status right.

### Release card (1200 x 630)
- Same frame. The version number is the image: Sora 600, 220px, bone, tracking -0.05em.
- Under it: up to 3 changes, Geist 24px, one line each.
- Kicker `EVERETT RELEASE`, date in mono.

### README header (GitHub README)
- The clean lockup only (`everett-lockup-light.svg` for GitHub light, `everett-lockup-dark.svg` for GitHub dark), on a transparent background, via `<picture>`. Display width 300px.
- No tile, background panel, border, frame, tagline, kicker, or version numbers in the image. The README banner is the lockup and nothing else.
- Retired: `everett-hero-light.svg` / `everett-hero-dark.svg` (1120x320 tiles). Do not use them as README headers.

## 8. Surfaces

| Surface | Canvas | Notes |
| --- | --- | --- |
| README | GitHub light and dark via `<picture>` | Transparent lockup only, then the positioning paragraph, install line, 3 links, 2 badges (release, license) in ink and Signal. |
| raitox.tech/everett | Ink | Large two-tone M6 beside a Sora 88px headline. Bone primary button. No glow, no pink, no pixel-tree icon. |
| Docs site | Ink | Same tokens. |
| Dashboard | Paper | DESIGN.md rules, mapped to these tokens. |
| Social, release, OG | Ink | Section 7. |

## 9. Do and don't

Do:
- Leave space. A view should look about one third empty.
- Show real agents and real session output in demos.
- Keep one big moment per page (the headline or the session replay) and keep the rest quiet.
- Pair every status color with a text label.

Don't:
- Purple or "AI" gradients, glow, glass, neon, drop shadows on flat surfaces.
- SaaS feature card grids, fake IDE or terminal chrome, stock art.
- Pills, more than one accent, or more than one display size per view.
- Version numbers or harness counts baked into images.
- Invented logos, testimonials, metrics, or speed claims.
