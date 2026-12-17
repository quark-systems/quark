// What a Quark build is, in words people read: the app's own build (__QUARK_BUILD__, from buildInfo.ts) and the
// `build`/`commit` quarkd and Quark Cloud report (crates/quark-build). A release reads as its version; a build after
// it says how far after, with the commit, so a build of main or a Quark Cloud deploy isn't taken for the release.
export const REPO_URL = "https://github.com/quark-systems/quark";

export interface BuildView { version: string; release: string; commit: string | null; commitsAfter: number | null; dirty: boolean }

export const APP_BUILD: BuildView = __QUARK_BUILD__;

/** Reads a full version (`0.5.0+51.gdefcd16d17d2.dirty`) back into its parts. */
export function parseVersion(v: string): BuildView {
  const [release, meta = ""] = v.split("+", 2);
  const parts = meta ? meta.split(".") : [];
  const dirty = parts.includes("dirty");
  const n = parts.find((p) => /^\d+$/.test(p));
  const g = parts.find((p) => /^g[0-9a-f]+$/.test(p));
  return { version: v, release, commit: g ? g.slice(1) : null, commitsAfter: n === undefined ? null : Number(n), dirty };
}

/** "Release", "51 changes after 0.5.0", "Built from defcd16d17d2", "…with local changes". */
export function buildText(b: BuildView): string {
  const base = b.commit === null ? "Release" : b.commitsAfter === 0 && !b.dirty ? "Release"
    : b.commitsAfter !== null ? `${b.commitsAfter} ${b.commitsAfter === 1 ? "change" : "changes"} after ${b.release}`
    : "Not yet released";
  return b.dirty ? `${base}, with changes not yet committed` : base;
}

export const commitUrl = (commit: string) => `${REPO_URL}/commit/${commit}`;
export const prUrl = (n: number) => `${REPO_URL}/pull/${n}`;
/** The changes merged since the release: GitHub's compare view. */
export const changesUrl = (b: BuildView) => b.commit && b.commitsAfter ? `${REPO_URL}/compare/v${b.release}...${b.commit}` : null;
export const releaseUrl = (b: BuildView) => `${REPO_URL}/releases/tag/v${b.release}`;
