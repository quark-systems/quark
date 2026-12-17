// The version rules of crates/quark-build/src/describe.rs, for buildInfo.ts (keep them alike). No Node, no globals:
// vite's config loads it too.
export interface BuildInfo { version: string; release: string; commit: string | null; commitsAfter: number | null; dirty: boolean }

export function describeVersion(release: string, raw: string): BuildInfo {
  let s = raw.trim();
  const dirty = s.endsWith("-dirty");
  if (dirty) s = s.slice(0, -"-dirty".length);
  let tag: string | null = null, commits: number | null = null, commit: string | null = null;
  const m = /^(.+)-(\d+)-g([0-9a-f]+)$/.exec(s);
  if (m) { tag = m[1]; commits = Number(m[2]); commit = m[3]; }
  else if (/^[0-9a-f]+$/.test(s)) commit = s;
  const ours = tag === `v${release}`;
  const d = dirty ? ".dirty" : "";
  const version = commit === null ? (dirty ? `${release}+dirty` : release)
    : ours && commits === 0 && !dirty ? release
    : ours ? `${release}+${commits}.g${commit}${d}`
    : `${release}+g${commit}${d}`;
  return { version, release, commit, commitsAfter: ours ? commits : null, dirty };
}
