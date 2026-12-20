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

test("install guides explain signed-out local MCP since 2.7.0", async () => {
  for (const name of ["quickstart.md", "auth.md", "agent-guide.md", "introduction.md", "claude-code-codex.md", "llms.txt"]) {
    const text = (await readFile(path.join(SITE_DIR, "dist", name), "utf8")).replace(/\s+/g, " ");
    assert.match(text, /(?:local (?:MCP|tools).{0,70}(?:signed out|without an account).{0,40}2\.7\.0|2\.7\.0.{0,70}local MCP.{0,40}signed out)/i, name);
    assert.match(text, /everett_ls/, name);
    assert.doesNotMatch(text, /published (?:\*\*)?2\.6\.1|source builds with (?:ce00afd|signed-out local MCP)/i, name);
  }
});

test("memory guides distinguish immediate recall from startup context", async () => {
  for (const page of ["shared-core", "agent-guide", "memory", "concepts"]) {
    const text = await readFile(path.join(SITE_DIR, "dist", page + ".md"), "utf8");
    assert.match(text, /everett(?: memory |_)recall/, page);
    assert.match(text, /memory\.db/, page);
    assert.match(text, /EVERETT_MEMORY_DB.{0,80}off/, page);
    assert.doesNotMatch(text, /every learned fact is\s+also saved/i, page);
  }
});

test("the handoff guide identifies the right session before sending and checks the original ID", async () => {
  for (const page of ["quickstart", "claude-code-codex"]) {
    const guide = await readFile(path.join(SITE_DIR, "dist", page + ".md"), "utf8");
    const list = guide.indexOf("everett ls --harness codex --hours 72 --json");
    const preview = guide.indexOf("everett send --to SESSION_ID --mode inbox --dry-run");
    const send = guide.indexOf('everett send --to SESSION_ID --mode inbox "');
    const status = guide.indexOf("everett status MESSAGE_ID --json");
    assert.ok(list >= 0 && list < preview && preview < send && send < status, page);
  }
});
