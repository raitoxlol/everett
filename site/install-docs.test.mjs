// Guards install-to-first-use docs against known dead ends. Reads sources, not site/dist.
//   node --test install-docs.test.mjs
import assert from "node:assert/strict";
import { access, readdir, readFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { test } from "node:test";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (file) => readFile(path.join(ROOT, file), "utf8");

// From `heading` to the next heading of the same or a higher level.
function section(text, heading) {
  const level = heading.indexOf(" ");
  const start = text.indexOf(`${heading}\n`);
  assert.notEqual(start, -1, `missing heading: ${heading}`);
  const body = text.slice(start + heading.length);
  const end = body.search(new RegExp(`^#{1,${level}} `, "m"));
  return end < 0 ? body : body.slice(0, end);
}

// A numbered pin in an install command is stale after the next release. Use `main` or the
// latest release, or a vX.Y.Z placeholder where the reader chooses one.
// CHANGELOG.md and RELEASE_NOTES.md describe a single release and are not scanned.
test("install commands do not pin a numbered release", async () => {
  const files = ["README.md", "site/build.mjs"];
  for (const dir of ["docs", "site/pages"]) {
    for (const name of await readdir(path.join(ROOT, dir))) {
      if (name.endsWith(".md")) files.push(`${dir}/${name}`);
    }
  }
  for (const name of await readdir(path.join(ROOT, "plugins"))) {
    const file = `plugins/${name}/README.md`;
    try {
      await access(path.join(ROOT, file));
      files.push(file);
    } catch {
      // A plugin without a README is outside this docs check.
    }
  }

  const pin = /raitoxlol\/everett\/v\d|releases\/download\/v\d|EVERETT_VERSION=v\d|-Version v\d|--tag v\d/;
  const found = [];
  for (const file of files) {
    (await read(file)).split("\n").forEach((line, i) => {
      if (pin.test(line)) found.push(`${file}:${i + 1}: ${line.trim()}`);
    });
  }
  assert.deepEqual(found, []);
});

// The dashboard ships in the release binary, so its demo must not require a Rust toolchain.
test("the demo does not send binary users to cargo", async () => {
  assert.doesNotMatch(section(await read("README.md"), "## Demo"), /cargo install/);
});

// `everett setup` installs hooks for every detected harness, Devin included
// (everett-rs/tests/onboard_schedule.rs), so these sections must not ask for a manual step.
test("onboarding docs do not ask for a hook install that onboarding already does", async () => {
  for (const [file, heading] of [
    ["README.md", "### What onboarding changes"],
    ["docs/auth.md", "## Register local agents without an account"],
  ]) {
    const text = section(await read(file), heading);
    assert.doesNotMatch(text, /(?:install-hooks|setup hooks) --[a-z]+ --apply/, `${file}: ${heading}`);
    assert.match(text, /Devin/, `${file}: ${heading}`);
  }
});
