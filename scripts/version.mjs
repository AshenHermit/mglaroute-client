// Shared version normalization for release tags and packaged version files.
// Accepts `0.2.16`, `0.2.16-beta`, `v0.2.16.beta`, `v0.2.16.beta.1` and
// canonicalizes the packaged pre-release separator to semver `-` so Cargo and
// Tauri accept it. Build metadata (`+build`) is preserved.
//
//   node scripts/version.mjs <tag-or-version>
//
// Prints the normalized version, or exits 2 on invalid input.
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const VERSION_RE = /^(\d+\.\d+\.\d+)(?:[.-]([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;
const BUILD_RE = /^[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*$/;

export function normalizeVersion(value, { allowV = false } = {}) {
  let text = String(value ?? "").trim();
  if (allowV && text.startsWith("v")) text = text.slice(1);
  const plus = text.indexOf("+");
  const build = plus >= 0 ? text.slice(plus) : "";
  if (plus >= 0) text = text.slice(0, plus);

  const match = VERSION_RE.exec(text);
  if (!match) return null;
  const [, core, pre] = match;
  if (build && !BUILD_RE.test(build.slice(1))) return null;
  return pre ? `${core}-${pre}${build}` : `${core}${build}`;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  const normalized = normalizeVersion(process.argv[2], { allowV: true });
  if (!normalized) {
    console.error(`Invalid version ${JSON.stringify(process.argv[2])}; expected x.y.z[-pre|+build]`);
    process.exit(2);
  }
  console.log(normalized);
}
