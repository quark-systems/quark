// Moving a project from Local to a Quark Cluster (quark#614). The desktop app holds the Quark
// Cloud sign-in, so it mints a short-lived token for the Cluster and hands it to this computer's
// quarkd, which sends the project there and freezes its copy here (POST /v1/projects/{id}:move).
// The token is used for that one request; nothing keeps it.
import { api, connectionKind, type MoveReport, type ProjectMove, type SplitSpec } from "./api";
import { listConnections, type Connection } from "./connections";
import { remoteAvailable } from "./remote";
import type { DataPlaneToken } from "./api/client";

/** The Clusters this app is signed in to, most recently used first. */
export function moveTargets(all: Connection[] = listConnections()): Connection[] {
  return all
    .filter((c) => c.kind === "cloud" && !!c.control && !!c.cluster)
    .sort((a, b) => (b.last_used ?? "").localeCompare(a.last_used ?? ""));
}

/** Whether this window can start a move: the desktop app, showing Local. */
export function canMove(): boolean {
  return remoteAvailable() && connectionKind() === "local";
}

const trim = (u: string) => u.trim().replace(/\/+$/, "");

/** The connection a move went to, matched by its address. */
export function targetOf(move: ProjectMove, all: Connection[] = listConnections()): Connection | null {
  const to = trim(move.moved_to);
  return moveTargets(all).find((c) => trim(c.address) === to) ?? null;
}

/** A fresh token for the Cluster, and its address. */
export async function clusterToken(c: Connection): Promise<DataPlaneToken & { address: string }> {
  if (!c.control || !c.cluster) throw new Error(`${c.name} is not a Quark Cluster.`);
  const { invoke } = await import("@tauri-apps/api/core");
  const t = await invoke<DataPlaneToken>("remote_token", { control: c.control, dataPlane: c.cluster, fresh: true });
  const address = t.address ?? c.address;
  if (!address) throw new Error(`${c.name} has no address yet. Open it once, then try again.`);
  return { ...t, address: trim(address) };
}

/** Moves the project to `c`, as one or as the projects of `split`. Answers what the Cluster did and, once moved, the move. */
export async function moveTo(projectId: string, c: Connection, split?: SplitSpec | null): Promise<MoveReport> {
  const t = await clusterToken(c);
  return api.moveProject(projectId, t.address, t.token, split);
}

/** Undoes a move to `c`: its copy there is archived and the project comes back here. */
export async function undoMove(projectId: string, c: Connection): Promise<ProjectMove> {
  const t = await clusterToken(c);
  return api.unmoveProject(projectId, t.token);
}

/** Moves the project back from `c` with the work done there since the move. */
export async function moveBack(projectId: string, c: Connection): Promise<ProjectMove> {
  const t = await clusterToken(c);
  return (await api.returnProject(projectId, t.token)).moved;
}

/** One line for a move the Cluster has not finished: what it said, or that it is still setting up. */
export function unfinished(r: MoveReport): string | null {
  if (r.moved) return null;
  const all = r.import.targets;
  if (all.length === 0) return "The Cluster answered without the project. Try again.";
  const t = all.find((x) => x.outcome !== "imported") ?? all[0];
  const which = all.length > 1 && t.name ? t.name : "the project";
  if (t.outcome === "pending") return `The Cluster is still setting ${which} up${t.detail ? `: ${t.detail}` : ""}. Move again to finish.`;
  return t.detail ?? `The Cluster did not take ${which}.`;
}

/** A move that made several projects there (teams and their program office). */
export const movedAsSplit = (m: ProjectMove) => (m.targets?.length ?? 0) > 1;
