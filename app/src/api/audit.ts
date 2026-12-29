// Audit log: POST /v1/audit-log/search and GET/PUT /v1/audit-log/settings.
// Shapes follow api/openapi.json.
// The search is a POST with a JSON body so a person filter (issuer/subject)
// never appears in a request address. Entries carry sign-in ids and email
// addresses; they stay in memory on the audit page only: this module never
// logs, never persists, and builds error messages from the daemon's error
// body only.
import { ApiError, NotAvailable, req } from "./client";

/** A person as stored in an entry: a snapshot, without any token. */
export interface AuditPerson {
  issuer?: string | null;
  subject?: string | null;
  name?: string | null;
  email?: string | null;
  proof?: string | null;
  proven: boolean;
}

/** The actor: a person, a device, or a Quark-internal cause. */
export interface AuditActor extends AuditPerson {
  kind: string;
  id?: string | null;
  device_id?: string | null;
}

/** The accountable person, with why they are accountable. */
export interface AuditAccountable extends AuditPerson {
  source: string;
}

/** Who a target was tied to before/after an owner change: ids and proof only. */
export interface AuditTie {
  issuer?: string | null;
  subject?: string | null;
  proof?: string | null;
}

export interface AuditEntry {
  seq: number;
  id: string;
  format_version: number;
  unknown_format: boolean;
  ts: string;
  action: string;
  result: string;
  target_kind: string;
  target_id: string;
  project_id?: string | null;
  actor: AuditActor;
  accountable: AuditAccountable;
  before?: AuditTie | null;
  after?: AuditTie | null;
  count?: number | null;
}

export interface AuditPrune {
  max_deleted_seq: number;
  latest_deleted_ts: string;
  total_deleted: number;
  pruned_at: string;
}

export interface AuditListResponse {
  entries: AuditEntry[];
  has_more: boolean;
  next_cursor?: number | null;
  retention_days?: number | null;
  pruned?: AuditPrune | null;
}

export interface AuditSettings {
  retention_days: number | null;
}

export interface AuditFilters {
  project_id?: string;
  /** Exact action, or a domain ending in a dot (e.g. `secret.`). */
  action?: string;
  result?: string;
  target_kind?: string;
  target_id?: string;
  /** Person filter: issuer and subject together, matching actor or accountable. */
  issuer?: string;
  subject?: string;
  /** Inclusive. RFC 3339. */
  from?: string;
  /** Exclusive. RFC 3339. */
  to?: string;
}

export interface AuditQuery extends AuditFilters {
  order?: "newest" | "oldest";
  /** Only `seq` below this (newest first paging). */
  before?: number;
  /** Only `seq` above this (oldest first paging). */
  after?: number;
  limit?: number;
}

/**
 * The JSON body for POST /v1/audit-log/search. Only known fields are sent,
 * unset ones are left out, numbers stay numbers. A person filter is only
 * sent whole: issuer and subject together. Pure, for tests.
 */
export function auditSearchBody(q: AuditQuery): Record<string, string | number> {
  const body: Record<string, string | number> = {};
  if (q.order === "oldest") body.order = "oldest";
  if (q.before !== undefined) body.before = q.before;
  if (q.after !== undefined) body.after = q.after;
  if (q.limit !== undefined) body.limit = q.limit;
  if (q.project_id) body.project_id = q.project_id;
  if (q.action) body.action = q.action;
  if (q.result) body.result = q.result;
  if (q.target_kind) body.target_kind = q.target_kind;
  if (q.target_id) body.target_id = q.target_id;
  if (q.issuer && q.subject) { body.issuer = q.issuer; body.subject = q.subject; }
  if (q.from) body.from = q.from;
  if (q.to) body.to = q.to;
  return body;
}

/** True for the 501 `audit_log_disabled` answer: the Quark does not offer the log. */
export function isAuditDisabled(e: unknown): boolean {
  return e instanceof ApiError && e.status === 501 && e.code === "audit_log_disabled";
}

/** True when the daemon has no audit-log route at all (older Quark). */
export function isAuditUnavailable(e: unknown): boolean {
  return e instanceof NotAvailable;
}

/** True for a 403: only admins of this Quark may read the log. */
export function isAuditForbidden(e: unknown): boolean {
  return e instanceof ApiError && e.status === 403;
}

/** True for a 401: the sign-in ended. The shared helper also raises the sign-in banner. */
export function isAuditUnauthorized(e: unknown): boolean {
  return e instanceof ApiError && e.status === 401;
}

// Audit calls go through `req` (so a 401 raises the sign-in banner and a
// 503 with the asleep header pauses like every other call), with two
// exceptions: a 501 keeps its error code, so `audit_log_disabled` can be
// shown plainly, and the call is not reported as an action.
const AUDIT_REQ = { keep501Code: true, quiet: true } as const;

export const auditApi = {
  auditLog: (q: AuditQuery = {}) =>
    req<AuditListResponse>("POST", "/v1/audit-log/search", auditSearchBody(q), false, undefined, AUDIT_REQ),
  auditLogSettings: () => req<AuditSettings>("GET", "/v1/audit-log/settings", undefined, false, undefined, AUDIT_REQ),
  setAuditLogRetention: (retention_days: number | null) =>
    req<AuditSettings>("PUT", "/v1/audit-log/settings", { retention_days }, false, undefined, AUDIT_REQ),
};
