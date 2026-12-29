import { currentSignin, daemonFetch, daemonUrl, enc, req, signinMovedSince, SigninMovedError } from "./client";

// The Project's library (artifacts): documents, pages, diagrams, images, data and files the
// coordinator, a worker or you published. Every change is a new version, kept in the Project repo.
export type LibraryKind = "doc" | "page" | "diagram" | "image" | "data" | "file";
export const LIBRARY_KINDS: LibraryKind[] = ["doc", "page", "diagram", "image", "data", "file"];

export interface Artifact {
  id: string; project_id: string; slug: string; title: string; kind: LibraryKind;
  summary?: string | null;
  /** `coordinator`, `user`, or `task:<task id>` for a worker. */
  created_by: string;
  task_id?: string | null;
  current_version: number;
  /** The current version's file name, MIME type and size. */
  file_name: string; mime: string; bytes: number;
  pinned: boolean;
  archived_at?: string | null;
  created_at: string; updated_at: string;
}
export interface ArtifactVersion {
  artifact_id: string; n: number; path: string; bytes: number; sha256: string; mime: string;
  note?: string | null; created_by: string; commit?: string | null; lfs: boolean; created_at: string;
}
/** Payload of `artifact.published` and `artifact.updated`. */
export interface ArtifactChanged { artifact: Artifact; version?: ArtifactVersion | null }
export interface UpdateArtifact { title?: string; summary?: string; pinned?: boolean; archived?: boolean }
export interface ArtifactQuery { kind?: LibraryKind; by?: string; task?: string; q?: string; archived?: boolean }

const base = (pid: string) => `/v1/projects/${enc(pid)}/artifacts`;
const query = (q: Record<string, string | number | boolean | undefined | null>) => {
  const s = Object.entries(q).filter(([, v]) => v !== undefined && v !== null && v !== "" && v !== false)
    .map(([k, v]) => `${k}=${enc(String(v))}`).join("&");
  return s ? `?${s}` : "";
};

/** Where a version's bytes are served. Pages and SVG come back as plain text. */
export function artifactContentUrl(pid: string, artifact: string, n: number): string {
  return `${daemonUrl()}${base(pid)}/${enc(artifact)}/versions/${n}/content`;
}

/** Where a comment points: the words quoted, with a little text either side. A pinned element
 *  quotes its text and names its path in `element`. */
export interface CommentAnchor { quote: string; prefix?: string | null; suffix?: string | null; element?: string | null }
/** `open` and `sent` are comments sent by hand; the rest are comment threads Quark answers. */
export type CommentState = "open" | "sent" | "working" | "queued" | "done" | "needs_you" | "failed" | "resolved";
/** One change a comment thread made: `find` became `replace`. */
export interface CommentEdit { find: string; replace: string }
export interface ArtifactComment {
  id: string; project_id: string; artifact_id: string; version: number; anchor?: CommentAnchor | null;
  body: string;
  /** `user`, `coordinator` or `task:<id>`. */
  author: string;
  state: CommentState;
  /** `coordinator` or `task:<id>`. */
  sent_to?: string | null; sent_at?: string | null;
  resolved_by?: string | null; resolve_note?: string | null; resolved_at?: string | null;
  created_at: string;
  /** A comment thread's side chat, with Quark's replies. */
  chat_id?: string | null;
  /** The version the thread's latest change made, and the change. */
  edit_version?: number | null; edits?: CommentEdit[];
  error?: string | null;
}

/** Where the library's pages load; `origin` is null when the sandbox is off. */
export interface ArtifactSandbox { origin: string | null }

/** Where version `n` of a page shows, on the sandbox's origin. */
export function pageUrl(origin: string, pid: string, artifactId: string, n: number): string {
  return `${origin}/${enc(pid)}/${enc(artifactId)}/${n}`;
}

export const artifactsApi = {
  /** Every Project's artifacts (the All projects library). */
  allArtifacts: (q: ArtifactQuery = {}) => req<Artifact[]>("GET", "/v1/artifacts" + query({ ...q })),
  artifactSandbox: () => req<ArtifactSandbox>("GET", "/v1/artifacts/sandbox"),
  artifactComments: (pid: string, id: string) => req<ArtifactComment[]>("GET", `${base(pid)}/${enc(id)}/comments`),
  /** With `thread`, Quark answers it at once, editing the spot when it asks for a change. */
  addArtifactComment: (pid: string, id: string, c: { body: string; version?: number; anchor?: CommentAnchor | null; thread?: boolean }) =>
    req<ArtifactComment>("POST", `${base(pid)}/${enc(id)}/comments`, c),
  replyToComment: (pid: string, id: string, cid: string, text: string) =>
    req<ArtifactComment>("POST", `${base(pid)}/${enc(id)}/comments/${enc(cid)}:reply`, { text }),
  stopComment: (pid: string, id: string, cid: string) =>
    req<ArtifactComment>("POST", `${base(pid)}/${enc(id)}/comments/${enc(cid)}:stop`, {}),
  /** A new version without the thread's change. */
  undoComment: (pid: string, id: string, cid: string) =>
    req<ArtifactComment>("POST", `${base(pid)}/${enc(id)}/comments/${enc(cid)}:undo`, {}),
  /** Records that the comment went to `to` (`coordinator` or `task:<id>`); the message itself goes by chat or steer. */
  markCommentSent: (pid: string, id: string, cid: string, to: string) =>
    req<ArtifactComment>("POST", `${base(pid)}/${enc(id)}/comments/${enc(cid)}:send`, { to }),
  resolveComment: (pid: string, id: string, cid: string, note?: string) =>
    req<ArtifactComment>("POST", `${base(pid)}/${enc(id)}/comments/${enc(cid)}:resolve`, note ? { note } : {}),
  reopenComment: (pid: string, id: string, cid: string) =>
    req<ArtifactComment>("POST", `${base(pid)}/${enc(id)}/comments/${enc(cid)}:reopen`, {}),
  artifacts: (pid: string, q: ArtifactQuery = {}) => req<Artifact[]>("GET", base(pid) + query({ ...q })),
  artifact: (pid: string, id: string) => req<Artifact>("GET", `${base(pid)}/${enc(id)}`),
  artifactVersions: (pid: string, id: string) => req<ArtifactVersion[]>("GET", `${base(pid)}/${enc(id)}/versions`),
  /** Adds a file, made by you; `slug` of an existing artifact adds a version to it. */
  addArtifact: (pid: string, file: Blob, q: { name: string; title?: string; kind?: LibraryKind; summary?: string; slug?: string; note?: string }) =>
    req<ArtifactChanged>("POST", base(pid) + query(q), file),
  /** A version made by you on `base`; refused with 409 `stale_version` when `base` is no longer current. */
  addArtifactVersion: (pid: string, id: string, file: Blob, q: { name?: string; base?: number; note?: string }) =>
    req<ArtifactChanged>("POST", `${base(pid)}/${enc(id)}/versions` + query(q), file),
  updateArtifact: (pid: string, id: string, body: UpdateArtifact) => req<Artifact>("PATCH", `${base(pid)}/${enc(id)}`, body),
  /** A version's bytes. */
  artifactContent: async (pid: string, id: string, n: number): Promise<Blob> => {
    const askedSignin = currentSignin();
    const r = await daemonFetch(artifactContentUrl(pid, id, n));
    if (signinMovedSince(askedSignin)) throw new SigninMovedError();
    if (!r.ok) throw new Error(`reading version ${n} failed (${r.status})`);
    const blob = await r.blob();
    if (signinMovedSince(askedSignin)) throw new SigninMovedError();
    return blob;
  },
};
