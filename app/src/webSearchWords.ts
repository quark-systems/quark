// Plain words for every web-search state. Pure, so each state is unit-tested.
// Unknown words from the engine are never shown raw: they become a general
// problem. Provider notice/data_use are shown exactly as the API sends
// them (see the screen); this file never invents provider copy.

import type { WebSearchKeyStatus, WebSearchProblemKind, WebSearchProvider, WebSearchState, WebSearchUnavailableReason, WebSearchWorkerHosts } from "./api/webSearch";

export const UNKNOWN_PROBLEM = "Something went wrong with web search. Try again.";

export function unavailableWords(reason: string | null | undefined): string {
  switch (reason) {
    case "no_secret_store": return "Web search needs a place to keep keys, and this Quark has none.";
    case "open_listener": return "Web search is not available while Quark listens openly.";
    default: return "Web search is not available here.";
  }
}

/** Hidden entirely (404, not_ready, not_in_quark_cloud); shown but inert when
 *  `available` is false for any other reason, including an unknown or missing one. */
export function webSearchVisibility(state: { available: boolean; unavailable_reason?: string | null }): "hidden" | "inert" | "full" {
  if (state.available) return "full";
  if (state.unavailable_reason === "not_ready" || state.unavailable_reason === "not_in_quark_cloud") return "hidden";
  return "inert";
}

export function keptInWords(keptIn: string | null | undefined): string | null {
  switch (keptIn) {
    case "keychain": return "your Keychain";
    case "keyring": return "the system keyring on Quark's machine";
    case "file": return "a sealed file on Quark's machine";
    case "managed": return "the Quark Cluster's secret store";
    default: return null;
  }
}

export function keyStatusWords(key: WebSearchKeyStatus): string {
  if (!key.saved) return "No key saved";
  const where = keptInWords(key.kept_in);
  return where ? `Key saved in ${where}` : "Key saved";
}

export function keyProblemWords(problem: string | null | undefined): string | null {
  switch (problem) {
    case "enter_again": return "The key could not be read. Enter it again.";
    case "store_failed": return "The key could not be stored. Try again.";
    default: return problem ? UNKNOWN_PROBLEM : null;
  }
}

export function stoppedWords(reason: string | null | undefined, name?: string): string {
  switch (reason) {
    case "key_refused": return "Stopped: the provider refused the key.";
    // The provider's own plan or credits, not Quark's daily limit.
    case "quota_used_up": return name ? `Stopped: the plan or credits at ${name} are used up.` : "Stopped: the plan or credits are used up.";
    default: return "Stopped. Something went wrong with web search.";
  }
}

export function problemKindWords(kind: string | null | undefined, name?: string): string {
  switch (kind) {
    case "key_refused": return "the provider refused the key";
    case "quota_used_up": return "the plan or credits were used up";
    case "too_many_requests": return name ? `${name} asked Quark to wait` : "the provider asked Quark to wait";
    case "request_refused": return "the provider refused the request";
    case "provider_failed": return "the provider failed";
    case "timed_out": return "the provider took too long to answer";
    case "unreadable_answer": return "the provider's answer could not be read";
    default: return "something went wrong";
  }
}

export function lastProblemWords(p: WebSearchProvider["last_problem"], name?: string): string | null {
  if (!p) return null;
  const when = localTime(p.at);
  return `Last problem: ${problemKindWords(p.kind, name)}${when ? `, ${when}` : ""}.`;
}

/** Our own daily limit reached: no more searches until the count starts anew. */
export function limitReachedWords(state: WebSearchState): string | null {
  return state.searches_today >= state.daily_limit ? "No more searches until it starts anew." : null;
}

export function waitingWords(until: string | null | undefined): string | null {
  if (!until) return null;
  const when = localTime(until);
  return when ? `Waiting until ${when}.` : null;
}

/** A local time in the person's own time zone, with the exact UTC instant for hover. */
export function localTime(iso: string | null | undefined): string | null {
  if (!iso) return null;
  const d = new Date(iso);
  if (!isFinite(d.getTime())) return null;
  return d.toLocaleString(undefined, { month: "short", day: "numeric", year: "numeric", hour: "numeric", minute: "2-digit" });
}

export function resetsWords(resetsAt: string | null | undefined): string | null {
  const when = localTime(resetsAt);
  return when ? `The count starts anew at ${when}.` : null;
}

export function workerHostsWords(hosts: WebSearchWorkerHosts | string | undefined): string | null {
  return hosts === "off" ? "Workers on worker hosts can't search yet." : null;
}

export function totalWords(state: WebSearchState): string {
  return `${state.searches_today} of ${state.daily_limit} searches today in all.`;
}

export function providerCountWords(p: WebSearchProvider): string {
  return `${p.searches_today} ${p.searches_today === 1 ? "search" : "searches"} today.`;
}

/** The one line under the switch, plus what turning it on/off means. */
export const WEB_SEARCH_SCOPE_LINE = "Only OpenCode workers use it, in all Projects.";
export const WEB_SEARCH_ON_LINE = "On reaches workers started, woken or relaunched afterwards. Off counts at once.";
export const WEB_SEARCH_KEYS_KEPT_LINE = "Switching off keeps the saved keys.";
export const WEB_SEARCH_TRANSCRIPT_LINE = "Search words and results stand in the worker's transcript.";

export function selectedProvider(state: WebSearchState): WebSearchProvider | null {
  return state.providers.find((p) => p.id === state.provider) ?? null;
}

export function hasKey(p: WebSearchProvider | null | undefined): boolean {
  return !!p?.key.saved;
}

/** Why a provider without a key can't be selected while the switch is on. */
export function noKeyWhileOnWords(p: WebSearchProvider): string {
  return `No key saved for ${p.name}. Save a key first, or turn the switch off.`;
}

export function missingSelectionWords(state: WebSearchState): string | null {
  if (!state.provider) return "No provider is selected. Pick a provider with a saved key, then turn the switch on.";
  const sel = selectedProvider(state);
  if (!sel?.key.saved) return `No key saved for ${sel?.name ?? "the selected provider"}. Save a key, then turn the switch on.`;
  return null;
}

/** Client-side check mirroring the engine: one line of visible ASCII, at most 512 characters. */
export function keyValueProblem(value: string): string | null {
  if (!value) return "Enter a key first.";
  if (value.length > 512) return "The key is too long: at most 512 characters.";
  if (/[^\x21-\x7e]/.test(value)) return "The key must be one line of visible characters, with no spaces.";
  return null;
}

export function isValidDailyLimit(v: unknown): v is number {
  return typeof v === "number" && Number.isInteger(v) && v >= 1 && v <= 10000;
}

export function dailyLimitProblem(v: unknown): string | null {
  return isValidDailyLimit(v) ? null : "Enter a whole number from 1 to 10,000.";
}

/** Only http(s) policy links open; anything else shows no link. */
export function policyUrl(url: string | null | undefined): string | null {
  if (!url) return null;
  try {
    const u = new URL(url);
    return u.protocol === "http:" || u.protocol === "https:" ? u.href : null;
  } catch { return null; }
}

export function removalConsequence(p: WebSearchProvider, state: WebSearchState): string[] {
  const lines = [`The ${p.name} key is removed.`];
  if (state.provider === p.id && state.enabled) lines.push("This is the selected provider, so searches stop until another provider is selected with a saved key.");
  return lines;
}
