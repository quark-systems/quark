// The agents an org chooses among, shared by the console's Settings and the Quark app's
// Connect an agent: their names, the names of their two ways to sign in, and which of those a
// Quark Cluster takes today.
import type { Account, AgentPolicy, HarnessInfo } from "./api";
import { waysFor, type SignInWay } from "./accounts";

/**
 * The agents an org chooses among, with the names of their two ways in. `onCluster` is how each signs
 * in on a Quark Cluster today, from the harness manifests: Claude Code takes a token from a subscription
 * (`host_token_command`) or an Anthropic API key, Codex a ChatGPT sign-in or an OpenAI API key, IBM Bob and Kiro
 * an API key (`key_env`); the rest can't add an account there yet. A policy can still be set ahead of that.
 */
export const AGENTS: {
  harness: string; name: string; subscription: string; apiKey: string; onCluster?: { subscription?: boolean; api_key?: boolean };
  /** Signs in only with a key where no one can open a browser (IBM Bob: its key comes from the person's IBMid plan), so no subscription way is offered there. */
  keyOnly?: boolean;
}[] = [
  { harness: "claude-code", name: "Claude Code", subscription: "Claude subscription", apiKey: "Anthropic API key", onCluster: { subscription: true, api_key: true } },
  { harness: "codex", name: "Codex", subscription: "ChatGPT sign-in", apiKey: "OpenAI API key", onCluster: { subscription: true, api_key: true } },
  { harness: "kiro", name: "Kiro", subscription: "AWS Builder ID", apiKey: "Kiro API key", onCluster: { subscription: true, api_key: true } },
  { harness: "bob", name: "IBM Bob", subscription: "IBMid", apiKey: "Bob API key", onCluster: { api_key: true }, keyOnly: true },
  { harness: "antigravity", name: "Antigravity CLI", subscription: "Google sign-in", apiKey: "Gemini API key" },
  { harness: "cursor-agent", name: "Cursor", subscription: "Cursor sign-in", apiKey: "Cursor API key" },
  { harness: "opencode", name: "OpenCode", subscription: "Provider sign-in", apiKey: "Provider API key" },
  { harness: "pi", name: "Pi", subscription: "Provider sign-in", apiKey: "Provider API key" },
];

/** One agent as Connect an agent shows it. */
export interface AgentChoice {
  harness: string;
  name: string;
  /** Each way to sign in: its button label, and whether it can be used here or why not. */
  ways: { way: SignInWay; label: string; usable: boolean; why?: string }[];
  /** Accounts already added for it. */
  accounts: number;
}

/**
 * What Connect an agent offers on a Quark Cluster, by group: agents the org approved that someone can
 * sign in to here (`ready`), ones it allows that this Cluster can't take yet (`unavailable`: not
 * installed, or no way in on a Cluster), and ones it doesn't allow (`notAllowed`).
 */
export function connectChoices(
  harnesses: HarnessInfo[], policies: AgentPolicy[], accounts: Account[], o: { keychain: boolean; org: string },
): { ready: AgentChoice[]; unavailable: (AgentChoice & { reason: string })[]; notAllowed: AgentChoice[] } {
  const ready: AgentChoice[] = [];
  const unavailable: (AgentChoice & { reason: string })[] = [];
  const notAllowed: AgentChoice[] = [];
  for (const a of AGENTS) {
    const h = harnesses.find((x) => x.id === a.harness);
    const p = policies.find((x) => x.harness === a.harness);
    const count = accounts.filter((x) => x.harness === a.harness && !x.default).length;
    const base = { harness: a.harness, name: h?.name ?? a.name, accounts: count };
    if (p && !p.allowed) { notAllowed.push({ ...base, ways: [] }); continue; }
    const open = h ? waysFor(h, { cloud: true, keychain: o.keychain, policies }) : [];
    const ways = (["subscription", "api_key"] as SignInWay[]).map((way) => {
      const label = way === "subscription" ? a.subscription : a.apiKey;
      const offOrg = !!p && !(way === "subscription" ? p.subscription : p.api_key);
      if (offOrg) return { way, label, usable: false, why: `${way === "subscription" ? "Subscriptions" : "API keys"} turned off by ${o.org}` };
      if (!open.includes(way)) return { way, label, usable: false, why: "Not on a Cluster yet" };
      return { way, label, usable: true };
    });
    if (!h || !h.install.installed) { unavailable.push({ ...base, ways, reason: "Not installed on this Cluster" }); continue; }
    if (!ways.some((w) => w.usable)) { unavailable.push({ ...base, ways, reason: "Can't sign in on a Cluster yet" }); continue; }
    ready.push({ ...base, ways });
  }
  return { ready, unavailable, notAllowed };
}
