// Agent generations: one start of an agent (a coordinator start, or a
// worker, reviewer or verifier generation), with what started it and who
// is accountable, as a snapshot from its launch. Shapes follow
// api/openapi.json (`AgentGeneration`): `kind` and `cause` are plain
// strings, so a value this version does not know still renders.
import type { Accountable, StartedBy } from "./attribution";
import { enc, req } from "./client";

export interface AgentGeneration {
  /** Opaque; only used to ask for the next page, never shown. */
  id: string;
  project_id: string;
  /** Absent for the coordinator. */
  task_id?: string | null;
  /** coordinator, worker, reviewer, verifier or unknown. */
  kind: string;
  generation: string;
  /** spawn, relaunch, recover, wake or unknown. */
  cause: string;
  started_by?: StartedBy | null;
  accountable?: Accountable | null;
  harness?: string | null;
  model?: string | null;
  started_at: string;
}

export const agentsApi = {
  /** Newest first. `before` is the id of the oldest entry of the previous page. */
  agentGenerations: (projectId: string, opts: { taskId?: string; limit?: number; before?: string } = {}) => {
    const q = new URLSearchParams();
    if (opts.taskId) q.set("task_id", opts.taskId);
    if (opts.limit !== undefined) q.set("limit", String(opts.limit));
    if (opts.before) q.set("before", opts.before);
    const s = q.toString();
    return req<AgentGeneration[]>("GET", `/v1/projects/${enc(projectId)}/agents${s ? `?${s}` : ""}`);
  },
};
