// Checks the generated homepage agent cards in site/dist.
//   node build.mjs && node --test homepage.test.mjs
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { test } from "node:test";

const SITE_DIR = path.dirname(fileURLToPath(import.meta.url));
const homepage = await readFile(path.join(SITE_DIR, "dist", "index.html"), "utf8");

const cardRe = (label) =>
  new RegExp(`href="https://www\\.raitox\\.tech/everett/setup/${label}"[^>]*>.*?<small>([^<]*)</small>`, "s");

test("Pi card advertises the extension tool bridge, not a CLI fallback", () => {
  const card = homepage.match(cardRe("pi"));
  assert.ok(card, "Pi card missing from homepage");
  assert.equal(card[1], "Extension tool bridge · no native MCP");
});

test("other agent cards keep their labels", () => {
  const expected = {
    "claude-code": "Hooks + MCP",
    codex: "Hooks + MCP",
    omp: "Extension + MCP",
    hermes: "Native plugin · MCP-only fallback",
    "grok-cli": "Local CLI · not Grok Bot",
    "devin-cli": "Session hooks + MCP",
  };
  for (const [slug, label] of Object.entries(expected)) {
    const card = homepage.match(cardRe(slug));
    assert.ok(card, `${slug} card missing from homepage`);
    assert.equal(card[1], label);
  }
});

const ldBlocks = (html) =>
  [...html.matchAll(/<script type="application\/ld\+json">(.*?)<\/script>/gs)].map((m) => JSON.parse(m[1]));
const visible = (html) => html.replace(/<script[\s\S]*?<\/script>/g, "").replace(/<[^>]+>/g, "")
  .replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&amp;/g, "&")
  .replace(/\s+/g, " ");

test("the Ask demo works as a direct link and keeps every reply without JavaScript", async () => {
  const page = await readFile(path.join(SITE_DIR, "dist/ask/index.html"), "utf8");
  const markdown = await readFile(path.join(SITE_DIR, "dist/ask.md"), "utf8");
  assert.match(homepage, /href="\.\/ask\/#try-it-offline"/);
  assert.match(page, /id="try-it-offline"/);
  assert.match(page, /class="ask-playback" hidden/);
  assert.match(page, /src="\.\.\/assets\/ask\.js" defer/);
  assert.doesNotMatch(homepage, /assets\/ask\.js/);
  const rows = [...page.matchAll(/<dt><span>([^<]+)<\/span><small>Replied<\/small><\/dt>\s*<dd><span>([^<]+)<\/span><\/dd>/g)];
  assert.deepEqual(rows.map(match => match[1]), ["claude/api", "codex/tests", "pi/rollout"]);
  for (const [, session, reply] of rows) {
    assert.ok(markdown.includes(session) && markdown.includes(reply));
  }
});

test("homepage SoftwareApplication JSON-LD matches the visible summary", () => {
  const [ld] = ldBlocks(homepage);
  assert.equal(ld["@type"], "SoftwareApplication");
  assert.ok(visible(homepage).includes(ld.description), "schema description is not visible on the homepage");
});

test("introduction FAQPage JSON-LD matches the visible questions and answers", async () => {
  const intro = await readFile(path.join(SITE_DIR, "dist", "introduction", "index.html"), "utf8");
  const faq = ldBlocks(intro)[0]["@graph"].find((n) => n["@type"] === "FAQPage");
  assert.ok(faq && faq.mainEntity.length >= 5, "FAQPage missing");
  const text = visible(intro);
  for (const q of faq.mainEntity) {
    assert.ok(text.includes(q.name), `question not visible: ${q.name}`);
    assert.ok(text.includes(q.acceptedAnswer.text), `answer not visible: ${q.name}`);
  }
});
