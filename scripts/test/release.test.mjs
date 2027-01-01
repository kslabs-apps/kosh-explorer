// node --test scripts/test/*.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { cpSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { CRATES, setVersion, versionOf } from "../set-version.mjs";
import { notes } from "../release-notes.mjs";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..");

test("versionOf takes release tags only", () => {
  assert.equal(versionOf("v0.1.0"), "0.1.0");
  assert.equal(versionOf("mac-v1.2.3"), "1.2.3");
  assert.equal(versionOf("windows-v10.0.1"), "10.0.1");
  for (const bad of ["0.1.0", "v01.0.0", "v0.1", "v0.1.0-dev", "linux-v0.1.0", undefined]) {
    assert.throws(() => versionOf(bad));
  }
});

test("setVersion writes the workspace and every own crate in Cargo.lock, once", () => {
  const dir = mkdtempSync(join(tmpdir(), "kosh-set-version-"));
  try {
    cpSync(join(ROOT, "Cargo.toml"), join(dir, "Cargo.toml"));
    cpSync(join(ROOT, "Cargo.lock"), join(dir, "Cargo.lock"));
    assert.equal(setVersion("v0.1.0", dir), "0.1.0");
    assert.match(readFileSync(join(dir, "Cargo.toml"), "utf8"), /\[workspace\.package\]\r?\nversion = "0\.1\.0"/);
    const lock = readFileSync(join(dir, "Cargo.lock"), "utf8");
    for (const name of CRATES) assert.match(lock, new RegExp(`name = "${name}"\\r?\\nversion = "0\\.1\\.0"`));
    assert.throws(() => setVersion("v0.2.0", dir), /no placeholder/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("release notes take the CHANGELOG section and name the right files", () => {
  const changelog = readFileSync(join(ROOT, "CHANGELOG.md"), "utf8");
  const all = notes(changelog, "v0.1.0");
  assert.match(all, /kosh-explorer-v0\.1\.0-macos-arm64\.dmg/);
  assert.match(all, /kosh-explorer-v0\.1\.0-windows-x64\.msi/);
  assert.match(all, /-R kslabs-apps\/kosh-explorer/);
  assert.doesNotMatch(notes(changelog, "mac-v0.1.0"), /windows-x64\.msi/);
  assert.doesNotMatch(notes(changelog, "windows-v0.1.0"), /macos-arm64\.dmg/);
  assert.match(notes(changelog, "v0.1.0", { buildPlace: "own", ksUtility: "v0.42.1" }), /Built on ks-utility v0\.42\.1\./);
  assert.throws(() => notes(changelog, "v9.9.9"), /no section/);
});
