import { enc, req, type ReqOptions } from "./client";

// Web search for OpenCode workers (quark-el2): one Quark-wide switch, one
// provider, per-provider write-only keys. The engine's part is not built
// yet; the demo server stands in for this shape. A key value is sent only
// in a PUT body and is never returned, logged or kept by the app.

export type WebSearchUnavailableReason = "not_ready" | "not_in_quark_cloud" | "no_secret_store" | "open_listener";
export type WebSearchWorkerHosts = "works" | "off";
export type WebSearchKeyProblem = "enter_again" | "store_failed";
export type WebSearchStoppedReason = "key_refused" | "quota_used_up";
export type WebSearchProblemKind = WebSearchStoppedReason | "too_many_requests" | "request_refused" | "provider_failed" | "timed_out" | "unreadable_answer";

export interface WebSearchKeyStatus {
  saved: boolean;
  kept_in?: string | null;
  problem?: WebSearchKeyProblem | null;
}

export interface WebSearchProvider {
  id: string;
  name: string;
  notice: string;
  data_use: string;
  policy_url: string;
  key: WebSearchKeyStatus;
  stopped?: { reason: WebSearchStoppedReason; status?: number | null; at: string } | null;
  last_problem?: { kind: WebSearchProblemKind; status?: number | null; at: string } | null;
  waiting_until?: string | null;
  searches_today: number;
}

export interface WebSearchState {
  available: boolean;
  unavailable_reason?: WebSearchUnavailableReason | null;
  can_change: boolean;
  enabled: boolean;
  provider: string | null;
  daily_limit: number;
  searches_today: number;
  resets_at: string;
  worker_hosts: WebSearchWorkerHosts;
  providers: WebSearchProvider[];
}

export type WebSearchPatch = { enabled?: boolean; provider?: string; daily_limit?: number };

export const webSearchApi = {
  webSearch: (options?: ReqOptions) => req<WebSearchState>("GET", "/v1/web-search", undefined, false, undefined, options),
  updateWebSearch: (patch: WebSearchPatch) => req<WebSearchState>("PATCH", "/v1/web-search", patch),
  saveWebSearchKey: (provider: string, value: string) =>
    req<WebSearchState>("PUT", `/v1/web-search/keys/${enc(provider)}`, { value }),
  removeWebSearchKey: (provider: string) => req<WebSearchState>("DELETE", `/v1/web-search/keys/${enc(provider)}`),
  retryWebSearch: (provider: string) => req<WebSearchState>("POST", `/v1/web-search/providers/${enc(provider)}/retry`, {}),
};
