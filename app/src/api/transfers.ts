// Handing work to another project where both live, or merging a project into one (quark#614): the
// plan, its preview, apply and undo.
import { ApiError, enc, req } from "./client";
import type { SplitPreview } from "./splits";

export interface TransferSpec {
  /** The project that takes it, by id. */
  to: string;
  /** Everything goes and this project is archived; the lists stay empty. */
  merge?: boolean;
  issues?: string[]; labels?: string[]; memories?: string[]; decisions?: string[]; artifacts?: string[];
}
export interface ProjectTransfer {
  project_id: string; revision: number; state: "proposed" | "applying" | "applied"; spec: TransferSpec;
  updated_by: string; updated_at: string;
  /** It is being applied or undone right now. */
  running?: boolean;
}
/** `targets` has one entry, the project that takes the work. */
export interface TransferPreview extends SplitPreview {
  /** Links between the two projects that become ordinary dependencies. */
  joined?: { project_id: string; issue_id: string; depends_on_project: string; depends_on_issue: string }[];
}
export interface UndoTransferPreview { blocked: string[]; changed: string[]; repos_stay: string[] }

const at = (id: string) => `/v1/projects/${enc(id)}/transfer`;

export const transfersApi = {
  /** The project's transfer plan, or the last one applied; null when it has none. */
  projectTransfer: (id: string) => req<ProjectTransfer>("GET", at(id))
    .catch((e) => { if (e instanceof ApiError && e.status === 404) return null; throw e; }),
  transferPreview: (id: string) => req<TransferPreview>("GET", `${at(id)}/preview`),
  /** Writes the plan over `revision` (0 for a first one). Refused with 409 when it changed since. */
  saveTransfer: (id: string, spec: TransferSpec, revision: number) => req<ProjectTransfer>("PUT", at(id), { spec, revision }),
  discardTransfer: (id: string) => req<void>("DELETE", at(id)),
  applyTransfer: (id: string, revision: number) => req<ProjectTransfer>("POST", `/v1/projects/${enc(id)}:transfer`, { revision }),
  undoTransferPreview: (id: string) => req<UndoTransferPreview>("GET", `${at(id)}/undo`),
  undoTransfer: (id: string) => req<ProjectTransfer>("POST", `/v1/projects/${enc(id)}:untransfer`),
};
