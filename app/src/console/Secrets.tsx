// Custom secrets: keys a person's tools read from an environment variable (HF_TOKEN, GROQ_API_KEY...),
// for services Quark has no connection for. A person adds one on Your account with the hosts it may
// go to and the header it travels in. Workers get a stand-in in that variable, and the Quark Cluster's
// edge swaps in the real value on requests to those hosts only, so the agent never holds it. For a
// tool the edge can't serve (it signs with the key, or sends it in a URL), the person can choose the
// weaker "real value" mode, where the value is in the worker's environment; an org can forbid that.
// Admins set the org's rules on Connections. Quark Cloud keeps the rules and the last 4 characters,
// never the value.
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { Banner, Button, Dialog, Field, Icon, IconButton, Menu, OptionCards, SecretField, Select, StatePill, TextInput, Toggle, TokenInput, useToast } from "../ui";
import { api, ApiError, ownerId, type CloudOrg, type CloudUser, type MySecret, type NewSecret, type SecretPolicy, type SecretRules } from "./api";
import { lastActive } from "./kit";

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
  if (h.endsWith(".atlassian.net") || h === "api.linear.app") return `Connect ${h === "api.linear.app" ? "Linear" : "Jira"} under Your connections instead.`;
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

/** Another secret of the person's that goes in the same header to one of the same hosts: the edge could only send one. */
export function clashWith(s: { id?: string; hosts: string[]; header: string; mode: "edge" | "value" }, all: MySecret[]): MySecret | null {
  if (s.mode !== "edge") return null;
  return all.find((o) => o.id !== s.id && o.mode === "edge" && o.header.toLowerCase() === s.header.toLowerCase()
    && o.hosts.some((h) => s.hosts.map((x) => x.toLowerCase()).includes(h.toLowerCase()))) ?? null;
}

/** The value's own leading prefix (hf_, sk-, r8_), kept on the stand-in for tools that check a key's shape. */
export function keyPrefix(value: string): string {
  return /^([A-Za-z0-9]{1,8}[_-])/.exec(value.trim())?.[1] ?? "";
}

/** What a worker's environment holds, shown in the form: the stand-in, or a masked real value. */
export function workerSees(env: string, mode: "edge" | "value", value: string, hint?: string): string {
  const name = env || "MY_SECRET";
  const pre = keyPrefix(value);
  if (mode === "value") return `${name}=${pre}••••••••${value ? value.trim().slice(-4) : hint ?? "••••"}`;
  return `${name}=${pre}quark-secret-…`;
}

/** How the secret travels, in words: "Swapped into Authorization: Bearer on 2 hosts". */
export function usedLine(s: Pick<MySecret, "mode" | "header" | "prefix" | "hosts">): string {
  if (s.mode === "value") return "In the worker's environment";
  return `${s.hosts.join(", ")} · ${s.header}${s.prefix ? `: ${s.prefix.trim()}` : ""}`;
}

function sentAsOf(header: string, prefix: string): SentAs {
  return SENT_AS.find((x) => x.id !== "other" && x.header.toLowerCase() === header.toLowerCase() && x.prefix === prefix)?.id ?? "other";
}

/** Why Quark Cloud refused a secret, in words for the form. */
function refusal(e: unknown): string {
  const code = e instanceof ApiError ? e.code : null;
  if (code === "clash") return "Another of your secrets already goes in that header to one of these hosts. The edge can send only one.";
  if (code === "not_allowed") return "Your org doesn't allow custom secrets.";
  if (code === "value_mode_not_allowed") return "Your org doesn't allow giving workers the real value.";
  if (code === "host_not_allowed") return "Your org doesn't allow secrets for one of these hosts.";
  return e instanceof Error ? e.message : String(e);
}

const rowClass = "flex min-h-[60px] min-w-0 flex-wrap items-center gap-x-3 gap-y-2 px-4 py-2.5";
const box = "rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line";

/** The person's own projects, by org, to pick which ones get a secret. */
type MyProject = { id: string; name: string; org: string };

/**
 * Your secrets, on Your account: the person's custom secrets as rows, with Add, Replace value, Edit and Remove.
 * Renders nothing on a Quark Cloud that doesn't offer custom secrets yet.
 */
export function MySecrets({ user, orgs }: { user: CloudUser; orgs: CloudOrg[] }) {
  const toast = useToast();
  const [data, setData] = useState<{ secrets: MySecret[]; rules: SecretRules; ready: boolean } | null>(null);
  const [editing, setEditing] = useState<{ secret: MySecret | null; preset?: string; valueOnly?: boolean } | null>(null);
  const [removing, setRemoving] = useState<MySecret | null>(null);
  const [projects, setProjects] = useState<MyProject[]>([]);
  const load = useCallback(async () => {
    try { setData(await api.mySecrets()); } catch { /* A Quark Cloud without custom secrets: no section. */ }
  }, []);
  useEffect(() => { void load(); }, [load]);
  useEffect(() => {
    let live = true;
    void Promise.all(orgs.map((o) => api.projects(o.id).then((ps) => ps.filter((p) => ownerId(p) === user.id).map((p) => ({ id: p.id, name: p.name, org: o.name }))).catch(() => [])))
      .then((all) => { if (live) setProjects(all.flat()); });
    return () => { live = false; };
  }, [orgs, user.id]);

  if (!data?.ready) return null;
  const names = (ids: string[] | null) => ids === null ? "All your projects" : ids.map((id) => projects.find((p) => p.id === id)?.name ?? "a removed project").join(", ");

  return (
    <section id="secrets" className="flex scroll-mt-6 flex-col gap-2.5" aria-labelledby="acc-secrets">
      <div className="flex flex-wrap items-baseline gap-x-2.5 gap-y-1">
        <h2 id="acc-secrets" className="m-0 text-[15px] leading-[1.4] font-semibold">Your secrets</h2>
        <span className="text-s text-dim">Keys your tools read from a variable, added only on the way to hosts you allow.</span>
        {data.rules.allowed && data.secrets.length > 0 && (
          <span className="ml-auto text-s"><Button className="h-7 px-2.5 text-s" onClick={() => setEditing({ secret: null })} data-testid="secret-add">Add a secret</Button></span>
        )}
      </div>
      {!data.rules.allowed && <Banner tone="neutral" title="Your org doesn't allow custom secrets.">Ask an admin to turn them on under Connections.</Banner>}
      {data.rules.allowed && data.secrets.length === 0 && (
        <div className={box}>
          <div className={rowClass} data-testid="secrets-empty">
            <span className="grid size-7 flex-none place-items-center text-dim"><Icon name="lock" size={18} /></span>
            <div className="flex min-w-[200px] flex-1 flex-col">
              <span className="font-semibold">No secrets yet</span>
              <span className="text-s text-dim">Add one when a tool needs a key, such as HF_TOKEN for Hugging Face.</span>
            </div>
            <div className="ml-auto flex flex-wrap items-center gap-2">
              <Button onClick={() => setEditing({ secret: null, preset: "huggingface" })}>Add Hugging Face</Button>
              <Button onClick={() => setEditing({ secret: null })} data-testid="secret-add">Add a secret</Button>
            </div>
          </div>
        </div>
      )}
      {data.secrets.length > 0 && (
        <div className={box} data-testid="my-secrets">
          {data.secrets.map((s) => (
            <div key={s.id} className={rowClass} data-testid="my-secret">
              <span className="grid size-7 flex-none place-items-center text-dim"><Icon name="lock" size={18} /></span>
              <div className="flex min-w-[200px] flex-1 flex-col">
                <span className="flex min-w-0 items-baseline gap-2"><span className="truncate font-semibold">{s.name}</span><span className="truncate font-mono text-s text-dim">{s.env}</span></span>
                <span className="text-s text-dim wrap-anywhere">{[usedLine(s), names(s.projects), s.last_used ? `last used ${lastActive(s.last_used).replace(/^Today/, "today").replace(/^Just now/, "just now")}` : "not used yet"].join(" · ")}</span>
              </div>
              <div className="ml-auto flex max-w-full flex-wrap items-center justify-end gap-2">
                {s.mode === "edge" ? <StatePill state="done" label="Added at the edge" /> : <StatePill state="warn" label={data.rules.value_mode ? "Real value" : "Off: real value not allowed"} />}
                <Button kind="quiet" onClick={() => setEditing({ secret: s, valueOnly: true })} aria-label={`Replace the value of ${s.name}`}>Replace value</Button>
                <Menu label={`More for ${s.name}`} align="end" groups={[
                  { actions: [{ label: "Edit…", testid: "secret-edit", onSelect: () => setTimeout(() => setEditing({ secret: s }), 0) }] },
                  { actions: [{ label: `Remove ${s.name}…`, danger: true, testid: "secret-remove", onSelect: () => setTimeout(() => setRemoving(s), 0) }] },
                ]} trigger={<IconButton label={`More for ${s.name}`}><Icon name="more" size={16} /></IconButton>} />
              </div>
            </div>
          ))}
        </div>
      )}
      {editing && (
        <SecretDialog secret={editing.secret} preset={editing.preset} valueOnly={editing.valueOnly} all={data.secrets} rules={data.rules} projects={projects}
          onClose={() => setEditing(null)}
          saved={async (name, added) => { await load(); toast(added ? `${name} is added` : `${name} is saved`); }} />
      )}
      <Dialog open={!!removing} onOpenChange={(o) => { if (!o) setRemoving(null); }} danger testid="remove-secret"
        title={`Remove ${removing?.name ?? ""}?`} keep="Keep it" action={`Remove ${removing?.name ?? ""}`} running="Removing…"
        consequences={removing ? [`Workers started from now on don't get ${removing.env}.`, removing.mode === "edge" ? `Requests to ${removing.hosts.join(", ")} stop carrying it within a minute.` : "Workers already running keep the value until they end.", "Quark deletes the stored value. Nothing changes with the service itself."] : undefined}
        onAction={async () => { if (!removing) return; await api.removeMySecret(removing.id); await load(); toast(`${removing.name} is removed`); }} />
    </section>
  );
}

/** Add a secret, edit one, or replace its value. */
function SecretDialog({ secret, preset, valueOnly, all, rules, projects, onClose, saved }: {
  secret: MySecret | null; preset?: string; valueOnly?: boolean; all: MySecret[]; rules: SecretRules; projects: MyProject[];
  onClose: () => void; saved: (name: string, added: boolean) => Promise<void>;
}) {
  const start = PRESETS.find((p) => p.id === preset);
  const [from, setFrom] = useState(start?.id ?? (secret ? "custom" : ""));
  const [name, setName] = useState(secret?.name ?? start?.name ?? "");
  const [env, setEnv] = useState(secret?.env ?? start?.env ?? "");
  const [hosts, setHosts] = useState<string[]>(secret?.hosts ?? start?.hosts ?? []);
  const [sent, setSent] = useState<SentAs>(secret ? sentAsOf(secret.header, secret.prefix) : start?.sent ?? "bearer");
  const [header, setHeader] = useState(secret?.header ?? "");
  const [prefix, setPrefix] = useState(secret?.prefix ?? "");
  const [mode, setMode] = useState<"edge" | "value">(secret?.mode ?? "edge");
  const [scope, setScope] = useState<"all" | "some">(secret?.projects ? "some" : "all");
  const [picked, setPicked] = useState<string[]>(secret?.projects ?? []);
  const [value, setValue] = useState("");
  const [refused, setRefused] = useState<string | null>(null);

  const pick = (id: string) => {
    const p = PRESETS.find((x) => x.id === id);
    setFrom(id);
    if (!p) return;
    setName(p.name); setEnv(p.env); setHosts(p.hosts); setSent(p.sent);
  };
  const how = SENT_AS.find((x) => x.id === sent)!;
  const h = sent === "other" ? header.trim() : how.header;
  const pre = sent === "other" ? prefix : how.prefix;
  const badHost = hosts.map(hostProblem).find(Boolean) ?? null;
  const notAllowedHost = rules.hosts ? hosts.find((x) => !hostMatches(x.replace(/^\*\./, ""), rules.hosts!)) : undefined;
  const blockedHost = hosts.find((x) => hostMatches(x.replace(/^\*\./, ""), rules.blocked));
  const clash = clashWith({ id: secret?.id, hosts, header: h, mode }, all);
  const envBad = envProblem(env) ?? (all.some((o) => o.id !== secret?.id && o.env === env) ? `You already have a secret in ${env}.` : null);
  const problems = valueOnly ? [] : [
    envBad,
    mode === "edge" && hosts.length === 0 ? "Add at least one host." : null,
    badHost, notAllowedHost ? `Your org doesn't allow secrets for ${notAllowedHost}.` : null,
    blockedHost ? `Your org blocks secrets for ${blockedHost}.` : null,
    mode === "edge" && sent === "other" && !/^[A-Za-z0-9-]{1,64}$/.test(h) ? "Name the header your tool sends the key in." : null,
    clash ? `${clash.name} already goes in ${clash.header} to ${clash.hosts.join(", ")}. The edge can send only one value there.` : null,
  ].filter(Boolean) as string[];
  const ready = (!secret || valueOnly ? value.trim().length > 0 : true) && (valueOnly || name.trim().length > 0) && problems.length === 0 && (scope === "all" || picked.length > 0);
  const show = useMemo(() => workerSees(env, mode, value, secret?.hint), [env, mode, value, secret?.hint]);

  const title = valueOnly ? `Replace the value of ${secret?.name}?` : secret ? `Edit ${secret.name}` : "Add a secret";
  return (
    <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} form testid="secret-dialog" title={title} keep="Cancel"
      action={valueOnly ? "Replace value" : secret ? "Save" : `Add ${name.trim() || "secret"}`} running="Saving…" canAct={ready}
      onAction={async () => {
        setRefused(null);
        const body: NewSecret = valueOnly && secret
          ? { name: secret.name, env: secret.env, hosts: secret.hosts, header: secret.header, prefix: secret.prefix, mode: secret.mode, projects: secret.projects, value: value.trim() }
          : { name: name.trim(), env, hosts: hosts.map((x) => x.trim().toLowerCase()), header: mode === "edge" ? h : "", prefix: mode === "edge" ? pre : "", mode,
              projects: scope === "all" ? null : picked, ...(value.trim() ? { value: value.trim() } : {}) };
        try { await api.setMySecret(body, secret?.id); } catch (e) { setRefused(refusal(e)); return false; }
        await saved(body.name, !secret);
      }}>
      {valueOnly ? (
        <p className="m-0 text-dim">Workers keep using {secret?.env}. Requests use the new value within a minute; the old one is deleted.</p>
      ) : (
        <>
          {!secret && (
            <Field label="Start from" hint="Fills in the form for a common tool. You can change every field.">
              <Select value={from} onValueChange={pick} aria-label="Start from" testid="secret-preset">
                <option value="" disabled>Choose a tool</option>
                {PRESETS.map((p) => <option key={p.id} value={p.id}>{p.label}</option>)}
              </Select>
            </Field>
          )}
          <div className="grid grid-cols-[repeat(auto-fit,minmax(220px,1fr))] gap-4">
            <Field label="Name" hint="Shown to you and to your agents.">
              <TextInput value={name} placeholder="Hugging Face" onChange={(e) => setName(e.target.value)} data-testid="secret-name" />
            </Field>
            <Field label="Variable" hint="The environment variable your tool reads." error={env && envBad ? envBad : undefined}>
              <TextInput mono value={env} placeholder="HF_TOKEN" invalid={!!(env && envBad)} onChange={(e) => setEnv(e.target.value.toUpperCase())} data-testid="secret-env" />
            </Field>
          </div>
          <Field label="How agents get it" group>
            <OptionCards name="secret-mode" value={mode} onChange={setMode} options={[
              { value: "edge", label: "Added at the edge (recommended)", description: "Workers get a stand-in. Quark adds the real key on requests to the hosts below, so the agent never sees it." },
              ...(rules.value_mode || mode === "value" ? [{ value: "value" as const, label: "Real value in the worker", description: "For tools that sign with the key, put it in a URL, or use it offline. Weaker: the agent can read it." }] : []),
            ]} />
          </Field>
          {mode === "value" && (
            <Banner tone="danger" title="The agent can read this value.">
              It can print it, send it to its model provider or post it anywhere your projects can reach. Quark hides it in the transcripts and logs it keeps, nothing more. Use it only for keys you can revoke.
            </Banner>
          )}
          {mode === "edge" && (
            <>
              <Field label="Allowed hosts" hint="The key is added only on requests to these. *.example.com covers its subdomains." error={hosts.length ? badHost ?? undefined : undefined}>
                <TokenInput value={hosts} onChange={setHosts} valid={(x) => !hostProblem(x)} label="Allowed hosts" placeholder="api.example.com" testid="secret-hosts" />
              </Field>
              <div className="grid grid-cols-[repeat(auto-fit,minmax(220px,1fr))] gap-4">
                <Field label="Sent as" hint="The header your tool puts the key in.">
                  <Select value={sent} onValueChange={(v) => setSent(v as SentAs)} aria-label="Sent as" testid="secret-sent">
                    {SENT_AS.map((x) => <option key={x.id} value={x.id}>{x.label}</option>)}
                  </Select>
                </Field>
                {sent === "other" && (
                  <div className="grid grid-cols-[minmax(0,3fr)_minmax(0,2fr)] gap-2">
                    <Field label="Header"><TextInput mono value={header} placeholder="X-Api-Token" onChange={(e) => setHeader(e.target.value)} /></Field>
                    <Field label="Before the key"><TextInput mono value={prefix} placeholder="none" onChange={(e) => setPrefix(e.target.value)} /></Field>
                  </div>
                )}
              </div>
            </>
          )}
          <Field label="Projects" hint={scope === "all" ? "Every worker in a project you own gets the variable." : mode === "edge" ? "Only their workers get the variable. Your projects share one place to run, so this keeps things tidy rather than walled off." : "Only their workers ever get the value."}>
            <Select value={scope} onValueChange={(v) => setScope(v as "all" | "some")} aria-label="Projects" testid="secret-scope">
              <option value="all">All your projects</option>
              <option value="some">Only some projects…</option>
            </Select>
          </Field>
          {scope === "some" && (
            <div className="flex flex-col rounded-m border border-line" data-testid="secret-projects">
              {projects.length === 0 && <span className="px-3 py-2.5 text-s text-dim">You have no projects yet.</span>}
              {projects.map((p) => (
                <label key={p.id} className="flex min-h-[44px] cursor-pointer items-center gap-3 border-t border-line px-3 first:border-t-0">
                  <Toggle checked={picked.includes(p.id)} label={`Give ${p.name} this secret`} onCheckedChange={(on) => setPicked((now) => on ? [...now, p.id] : now.filter((x) => x !== p.id))} />
                  <span className="min-w-0 flex-1 truncate">{p.name}</span>
                  <span className="text-s text-dim">{p.org}</span>
                </label>
              ))}
            </div>
          )}
        </>
      )}
      <div className="flex flex-col gap-1.5">
        <span className="font-medium">{secret ? "New value" : "Value"}</span>
        <SecretField label={`The value of ${name || "the secret"}`} value={value} onChange={(v) => { setValue(v); setRefused(null); }} state={refused ? "error" : "idle"} error={refused} testid="secret-value" />
        <span className="text-s text-dim">{secret && !valueOnly ? "Leave it empty to keep the saved value. " : ""}Stored sealed at the Quark Cluster's edge. You won't see it again.</span>
      </div>
      {!valueOnly && (
        <div className="flex flex-col gap-1 rounded-m border border-line bg-surface-1 px-3 py-2.5" data-testid="secret-preview">
          <span className="text-xs font-semibold tracking-[0.04em] text-faint uppercase">What a worker sees</span>
          <code className="font-mono text-s wrap-anywhere">{show}</code>
          <span className="text-s text-dim">{mode === "edge" ? "A stand-in. On its way to an allowed host it becomes your key; anywhere else it signs in to nothing." : "The real value, in the environment of the chosen projects' workers."}</span>
        </div>
      )}
      {problems.length > 0 && (env || hosts.length > 0) && <p className="m-0 text-s text-danger-fg" role="alert">{problems[0]}</p>}
    </Dialog>
  );
}

/** "Any host", or the list. */
const hostsWord = (h: string[] | null) => (h === null ? "Any host" : h.length ? h.join(", ") : "None");

/**
 * Custom secrets on Connections (admins): whether members may keep them, whether the real value may
 * reach workers, and which hosts. Renders nothing on a Quark Cloud that doesn't offer them yet.
 */
export function OrgSecretPolicy({ org }: { org: CloudOrg }) {
  const toast = useToast();
  const [p, setP] = useState<SecretPolicy | null>(null);
  const [editing, setEditing] = useState<"hosts" | "blocked" | null>(null);
  const [typed, setTyped] = useState<string[]>([]);
  const [anyHost, setAnyHost] = useState(true);
  const load = useCallback(async () => { try { setP(await api.secretPolicy(org.id)); } catch { setP(null); } }, [org.id]);
  useEffect(() => { void load(); }, [load]);
  if (!p) return null;
  const save = async (next: Partial<SecretPolicy>, said: string) => {
    const v = await api.setSecretPolicy(org.id, { allowed: p.allowed, value_mode: p.value_mode, hosts: p.hosts, blocked: p.blocked, ...next });
    setP({ ...p, ...v }); toast(said);
  };
  const counts = typeof p.secrets === "number" ? `${p.people ?? 0} ${p.people === 1 ? "person keeps" : "people keep"} ${p.secrets} ${p.secrets === 1 ? "secret" : "secrets"}${p.value_secrets ? ` · ${p.value_secrets} with the real value` : ""}` : null;

  return (
    <section className="flex flex-col gap-2.5" aria-labelledby="conn-secrets">
      <div className="flex flex-wrap items-baseline gap-x-2.5 gap-y-1">
        <h2 id="conn-secrets" className="m-0 text-[15px] leading-[1.4] font-semibold">Custom secrets</h2>
        <span className="text-s text-dim">Keys members add for tools Quark has no connection for. You never see their values.</span>
      </div>
      <div className={box} data-testid="secret-policy">
        <div className={rowClass}>
          <div className="flex min-w-[200px] flex-1 flex-col">
            <span className="font-semibold">Members can add custom secrets</span>
            <span className="text-s text-dim">{p.allowed ? counts ?? "On" : "Off. Members' secrets stop reaching their projects within a minute."}</span>
          </div>
          <Toggle checked={p.allowed} label="Members can add custom secrets" testid="policy-allowed"
            onCheckedChange={(on) => void save({ allowed: on }, on ? "Members can add custom secrets" : "Custom secrets are off")} />
        </div>
        <div className={rowClass}>
          <div className="flex min-w-[200px] flex-1 flex-col">
            <span className="font-semibold">Real value in the worker</span>
            <span className="text-s text-dim">{p.value_mode ? "Allowed, for tools the edge can't serve. Agents can read these values." : "Not allowed. Secrets that used it stay off until switched to the edge."}</span>
          </div>
          {p.value_mode && <StatePill state="warn" label="Weaker" />}
          <Toggle checked={p.value_mode} disabled={!p.allowed} label="Allow the real value in the worker" testid="policy-value"
            onCheckedChange={(on) => void save({ value_mode: on }, on ? "Real values are allowed" : "Real values are no longer allowed")} />
        </div>
        <div className={rowClass}>
          <div className="flex min-w-[200px] flex-1 flex-col">
            <span className="font-semibold">Allowed hosts</span>
            <span className="text-s text-dim wrap-anywhere">{hostsWord(p.hosts)}</span>
          </div>
          <Button disabled={!p.allowed} onClick={() => { setTyped(p.hosts ?? []); setAnyHost(p.hosts === null); setEditing("hosts"); }}>Change…</Button>
        </div>
        <div className={rowClass}>
          <div className="flex min-w-[200px] flex-1 flex-col">
            <span className="font-semibold">Blocked hosts</span>
            <span className="text-s text-dim wrap-anywhere">{hostsWord(p.blocked)}</span>
          </div>
          <Button disabled={!p.allowed} onClick={() => { setTyped(p.blocked); setEditing("blocked"); }}>Change…</Button>
        </div>
      </div>
      <Dialog open={!!editing} onOpenChange={(o) => { if (!o) setEditing(null); }} form testid="policy-hosts"
        title={editing === "hosts" ? "Which hosts may members' secrets go to?" : "Which hosts may no secret go to?"}
        keep="Cancel" action="Save" running="Saving…"
        onAction={async () => {
          if (editing === "hosts") await save({ hosts: anyHost ? null : typed }, "Allowed hosts are saved");
          else await save({ blocked: typed }, "Blocked hosts are saved");
        }}>
        {editing === "hosts" && (
          <OptionCards name="policy-any" value={anyHost ? "any" : "list"} onChange={(v) => setAnyHost(v === "any")} options={[
            { value: "any", label: "Any host", description: "Except the hosts Quark already signs in to." },
            { value: "list", label: "Only these hosts", description: "Members pick from this list." },
          ]} />
        )}
        {(editing === "blocked" || !anyHost) && (
          <Field label={editing === "hosts" ? "Hosts" : "Blocked hosts"} hint="*.example.com covers its subdomains.">
            <TokenInput value={typed} onChange={setTyped} valid={(x) => !hostProblem(x)} label="Hosts" placeholder="api.example.com" />
          </Field>
        )}
      </Dialog>
    </section>
  );
}
