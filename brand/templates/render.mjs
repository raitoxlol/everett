import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const [card, output, version, date, change] = process.argv.slice(2);
if (!["social", "release"].includes(card) || !output) {
  console.error("Usage: node brand/templates/render.mjs <social|release> <output.png> [version date change]");
  process.exit(1);
}

const url = new URL(`./${card}-card.html`, import.meta.url);
for (const [key, value] of Object.entries({ version, date, change })) {
  if (value !== undefined) url.searchParams.set(key, value);
}

const profile = mkdtempSync(join(tmpdir(), "everett-card-"));
try {
  execFileSync(process.env.CHROME_BIN || "chromium", [
    "--headless", "--disable-gpu", "--hide-scrollbars", "--window-size=1200,630",
    "--force-device-scale-factor=1", "--virtual-time-budget=1500",
    `--user-data-dir=${profile}`, `--screenshot=${output}`, url.href,
  ], { cwd: fileURLToPath(new URL("../../", import.meta.url)) });
} finally {
  rmSync(profile, { recursive: true, force: true });
}
