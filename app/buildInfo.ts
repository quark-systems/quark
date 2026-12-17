// What this app build is, for vite.config.ts and vite.console.config.ts to define as __QUARK_BUILD__. The same rules
// as crates/quark-build (keep them alike): QUARK_BUILD (a `git describe --tags --long --abbrev=12 --dirty` string,
// set by image builds whose source copy has no .git), then `<repo>/.quark-build`, then git itself.
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describeVersion, type BuildInfo } from "./src/buildVersion.ts";

export function buildInfo(appDir: string): BuildInfo {
  const root = resolve(appDir, "..");
  const cargoToml = resolve(root, "Cargo.toml");
  const cargo = existsSync(cargoToml) ? readFileSync(cargoToml, "utf8") : "";
  const release = /^\[workspace\.package\][\s\S]*?^version = "([^"]+)"/m.exec(cargo)?.[1]
    ?? (JSON.parse(readFileSync(resolve(appDir, "package.json"), "utf8")) as { version: string }).version;
  const file = resolve(root, ".quark-build");
  let raw = process.env.QUARK_BUILD?.trim() || (existsSync(file) ? readFileSync(file, "utf8") : "");
  if (!raw) {
    try {
      raw = execFileSync("git", ["-C", root, "describe", "--tags", "--match", "v[0-9]*", "--long", "--abbrev=12", "--dirty", "--always"],
        { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] });
    } catch { raw = ""; }
  }
  return describeVersion(release, raw);
}
