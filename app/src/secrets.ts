// Custom secrets: keys a project's tools read from an environment variable (HF_TOKEN, GROQ_API_KEY...),
// for services Quark has no connection for. Each project keeps its own, so two projects can hold
// different values for the same variable. On Quark Cloud a worker gets a stand-in, and the Quark
// Cluster's edge swaps in the real value on requests to the allowed hosts only, so the agent never
// holds it. For a tool the edge can't serve (it signs with the key, or sends it in a URL), the
// project can use the weaker "real value" mode; an org can forbid that. A local project has no
// edge: its workers get the real value from where Quark keeps it. The rules and helpers here are shared by
// project Settings (components/ProjectSecrets) and the console's org policy.

import type { SecretPlace, SecretsKind, SecretsOff } from "./api/projects";

/** One of a project's secrets. Quark keeps the rules and the last 4 characters, never shows the value. */
export interface ProjectSecret {
  id: string; name: string; env: string; hosts: string[]; header: string; prefix: string;
  mode: "edge" | "value"; hint: string; since: string; last_used?: string | null;
  /** Which store has the value; null at the edge, or when the store has lost it. */
  kept_in?: SecretPlace | null;
  /** An earlier value may still be in the system keyring; Quark deletes it once it can. */
  old_copy?: boolean;
}
/** Where Quark keeps values now; `place` null when it keeps none. Absent from an older Quark. */
export interface SecretStorage {
  place: SecretPlace | null; off?: SecretsOff | null;
  keyring?: "unlocked" | "locked" | "absent" | "failing" | null; file?: string | null;
  in_keyring?: number; old_copies?: number;
  /** Why some saved secrets can't be read now, and what to do. */
  problem?: string | null;
}
/** What the project's org allows. hosts null = any host. */
export interface SecretRules { allowed: boolean; value_mode: boolean; hosts: string[] | null; blocked: string[] }
/** GET /v1/projects/{id}/secrets. where: "cloud" has the edge; "local" gives workers the value. */
export interface ProjectSecrets { secrets: ProjectSecret[]; rules: SecretRules; where: "local" | "cloud"; storage?: SecretStorage }
export type NewSecret = Omit<ProjectSecret, "id" | "hint" | "since" | "last_used" | "kept_in" | "old_copy"> & { value?: string };

/** A store as copy names it, after "in". */
export const PLACE: Record<SecretPlace, string> = {
  keychain: "your Keychain",
  keyring: "the system keyring on Quark's machine",
  file: "a sealed file on Quark's machine",
  managed: "the Quark Cluster's secret store",
};

/** Where a new key or token goes, after "in", from what the daemon says it has. */
export function secretsHome(kind: SecretsKind | undefined): string {
  if (kind === "managed") return PLACE.managed;
  return kind === "local" ? "the system keyring or a sealed file on Quark's machine" : PLACE.keychain;
}

/** Why this Quark stores no secrets, and who can change that. */
export function secretsOffText(why: SecretsOff | null | undefined): string {
  if (why === "hosted_unchecked") return "Nothing checks who opens it, so anyone who reaches its address could change them. Whoever runs it can have each device sign in with a code.";
  if (why === "hosted_macos") return "A hosted Quark on a Mac stores none until whoever runs it turns that on.";
  if (why === "unsupported") return "Quark can't store them on this system.";
  return "Whoever runs it turned that off, and can turn it on again.";
}

/** What is left of replaced and removed values, or null. */
export function oldCopiesText(n: number | undefined): string | null {
  if (!n) return null;
  return `${n === 1 ? "One replaced or removed value" : `${n} replaced or removed values`} may still be in the system keyring, which Quark can't open now. Quark deletes ${n === 1 ? "it" : "them"} once the keyring is unlocked.`;
}

/** Ways a tool sends its key, as the edge can put it back: a whole header, after a prefix. */
export const SENT_AS = [
  { id: "bearer", label: "Authorization: Bearer …", header: "Authorization", prefix: "Bearer " },
  { id: "token", label: "Authorization: token …", header: "Authorization", prefix: "token " },
  { id: "x-api-key", label: "X-API-Key: …", header: "X-API-Key", prefix: "" },
  { id: "other", label: "Another header…", header: "", prefix: "" },
] as const;
export type SentAs = (typeof SENT_AS)[number]["id"];

/** Starting forms for common tools. Only a form: the person can change every field. */
export const PRESETS: { id: string; label: string; name: string; env: string; hosts: string[]; sent: SentAs }[] = [
  { id: "huggingface", label: "Hugging Face", name: "Hugging Face", env: "HF_TOKEN", hosts: ["huggingface.co", "*.huggingface.co"], sent: "bearer" },
  { id: "openai-compatible", label: "OpenAI-compatible API", name: "", env: "OPENAI_API_KEY", hosts: [], sent: "bearer" },
  { id: "replicate", label: "Replicate", name: "Replicate", env: "REPLICATE_API_TOKEN", hosts: ["api.replicate.com"], sent: "bearer" },
  { id: "groq", label: "Groq", name: "Groq", env: "GROQ_API_KEY", hosts: ["api.groq.com"], sent: "bearer" },
  { id: "npm", label: "npm registry", name: "npm", env: "NPM_TOKEN", hosts: ["registry.npmjs.org"], sent: "bearer" },
  { id: "custom", label: "Something else", name: "", env: "", hosts: [], sent: "bearer" },
];

/** Variables Quark sets itself, which a secret can't take over. */
const RESERVED = [/^QUARK_/, /^AWS_/, /^CLAUDE_/, /^ANTHROPIC_/, /^CODEX_/, /^OPENAI_BASE_URL$/, /^KIRO_/, /^BOB_/, /^GH_TOKEN$/, /^GITHUB_TOKEN$/, /^GIT_/,
  /^PATH$/, /^HOME$/, /^USER$/, /^SHELL$/, /^LANG$/, /^TERM$/, /^SSL_CERT_FILE$/, /^REQUESTS_CA_BUNDLE$/, /^NODE_EXTRA_CA_CERTS$/, /^CURL_CA_BUNDLE$/, /^LD_/, /^DYLD_/];

/** Hosts Quark already signs in to for the person: a secret can't send something else there. */
const QUARK_HOSTS = ["github.com", "api.github.com", "api.anthropic.com", "api.openai.com", "chatgpt.com"];

/** What's wrong with a variable name, or null. */
export function envProblem(env: string): string | null {
  if (!env) return "Name the variable your tool reads, such as HF_TOKEN.";
  if (!/^[A-Z_][A-Z0-9_]{0,63}$/.test(env)) return "Use capital letters, digits and _, starting with a letter or _.";
  if (RESERVED.some((r) => r.test(env))) return `Quark sets ${env} itself. Pick the name your tool reads instead.`;
  return null;
}

/** What's wrong with one allowed host, or null. Wildcards cover one level of subdomains: *.example.com. */
export function hostProblem(host: string): string | null {
  const h = host.trim().toLowerCase();
  if (h === "*" || /^\*\.[a-z0-9-]+$/.test(h)) return `${host} is too broad. Name the service's own host, such as api.example.com.`;
  if (!/^(\*\.)?([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/.test(h)) return `${host} isn't a host name. Leave out https:// and any path.`;
  const bare = h.replace(/^\*\./, "");
  if (QUARK_HOSTS.some((q) => q === bare || q.endsWith(`.${bare}`))) return `Quark already signs in to ${bare} for you, so a secret can't go there.`;
  if (h.endsWith(".atlassian.net") || h === "api.linear.app") return `Use the project's issue tracking for ${h === "api.linear.app" ? "Linear" : "Jira"} instead.`;
  return null;
}

/** Whether `host` matches one of `patterns` (an exact name, or *.domain for its subdomains). */
export function hostMatches(host: string, patterns: string[]): boolean {
  const h = host.toLowerCase();
  return patterns.some((p) => {
    const q = p.toLowerCase();
    return q === h || (q.startsWith("*.") && (h.endsWith(q.slice(1)) || h === q.slice(2)));
  });
}

/** Another secret of the project's that goes in the same header to one of the same hosts: the edge could only send one. */
export function clashWith(s: { id?: string; hosts: string[]; header: string; mode: "edge" | "value" }, all: ProjectSecret[]): ProjectSecret | null {
  if (s.mode !== "edge") return null;
  return all.find((o) => o.id !== s.id && o.mode === "edge" && o.header.toLowerCase() === s.header.toLowerCase()
    && o.hosts.some((h) => s.hosts.map((x) => x.toLowerCase()).includes(h.toLowerCase()))) ?? null;
}

/** The value's own leading prefix (hf_, sk-, r8_), shown on a masked value. */
export function keyPrefix(value: string): string {
  return /^([A-Za-z0-9]{1,8}[_-])/.exec(value.trim())?.[1] ?? "";
}

/** What a worker's environment holds, shown in the form: the stand-in quarkd gives it, or a masked real value. */
export function workerSees(env: string, mode: "edge" | "value", value: string, hint?: string): string {
  const name = env || "MY_SECRET";
  if (mode === "value") return `${name}=${keyPrefix(value)}••••••••${value ? value.trim().slice(-4) : hint ?? "••••"}`;
  return `${name}=quark-edge-secret-…`;
}

/** How the secret travels, in words: "Swapped into Authorization: Bearer on 2 hosts". */
export function usedLine(s: Pick<ProjectSecret, "mode" | "header" | "prefix" | "hosts">): string {
  if (s.mode === "value") return "In the worker's environment";
  return `${s.hosts.join(", ")} · ${s.header}${s.prefix ? `: ${s.prefix.trim()}` : ""}`;
}

/** When a secret was last given to a worker, in words. Null means Quark
 * has no record — the secret may have been used before recording started —
 * so it must not claim the secret was never used. */
export function usedAgo(iso?: string | null): string {
  if (!iso) return "No use recorded yet";
  const min = Math.round((Date.now() - Date.parse(iso)) / 60000);
  if (min < 1) return "used just now";
  if (min < 60) return `used ${min} min ago`;
  if (min < 60 * 24) return `used ${Math.round(min / 60)} h ago`;
  return `used ${new Date(iso).toLocaleDateString(undefined, { month: "short", day: "numeric" })}`;
}

export function sentAsOf(header: string, prefix: string): SentAs {
  return SENT_AS.find((x) => x.id !== "other" && x.header.toLowerCase() === header.toLowerCase() && x.prefix === prefix)?.id ?? "other";
}

