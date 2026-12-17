// Which Quark Cloud release a runtime runs, from the version it reports (crates/quark-build) and the release list.
import type { CloudRelease } from "./api";

/** The release whose build a runtime reports: the same version, or the same commit in its `g<hash>`. */
export function releaseOf(version: string | null | undefined, releases: CloudRelease[]): CloudRelease | null {
  if (!version) return null;
  const exact = releases.find((r) => r.version === version);
  if (exact) return exact;
  const hash = /(?:^|[+.])g([0-9a-f]{7,})/.exec(version)?.[1];
  return hash ? releases.find((r) => r.commit.startsWith(hash) || hash.startsWith(r.commit.slice(0, hash.length))) ?? null : null;
}

/** How many releases came after `r` (newest-first list); null when it isn't in the list. */
export function releasesBehind(r: CloudRelease | null, releases: CloudRelease[]): number | null {
  if (!r) return null;
  const i = releases.findIndex((x) => x.id === r.id);
  return i < 0 ? null : i;
}

/** The pull requests in every release after `from` up to the newest, newest first: what an upgrade brings. */
export function changesSince(from: CloudRelease | null, releases: CloudRelease[]): CloudRelease["changes"] {
  const i = from ? releases.findIndex((x) => x.id === from.id) : releases.length;
  return releases.slice(0, i < 0 ? releases.length : i).flatMap((r) => r.changes);
}
