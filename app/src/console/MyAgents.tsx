// "Your agents": the coding agents a person has connected with their own account, the same list
// on Home and on Your account. A person connects each once, and every project they run uses it.
// Connecting pastes a token or key into the one secret field; it is checked, stored sealed at the
// Quark Cluster's edge and never shown again. Disconnecting asks first.
import React, { useCallback, useEffect, useState } from "react";
import { AGENTS } from "../agentCatalog";
import { AgentRow, Banner, CopyField, Dialog, EmptyState, SecretField, Spinner, useToast } from "../ui";
import { api, type AgentPolicy, type MyAgent } from "./api";
import { policyFor, PROJECT_AGENTS } from "./Agents";

/** What a person stores for each agent (quark-control PERSON_AGENT_KINDS), and how they get it. */
export const MY_AGENTS: { kind: string; harness: string; method: "subscription" | "api_key"; what: string; vendor: string; command?: string; steps: string }[] = [
  { kind: "claude", harness: "claude-code", method: "subscription", what: "Claude subscription", vendor: "Anthropic", command: "claude setup-token", steps: "Paste the token it prints" },
  { kind: "kiro", harness: "kiro", method: "api_key", what: "Kiro API key", vendor: "AWS", steps: "Make an API key in Kiro's settings, then paste it" },
  { kind: "bob", harness: "bob", method: "api_key", what: "Bob API key", vendor: "IBM", steps: "Make an API key in IBM Bob's settings, then paste it" },
  { kind: "codex", harness: "codex", method: "api_key", what: "OpenAI API key", vendor: "OpenAI", steps: "Make an API key in the OpenAI platform's API keys page, then paste it" },
];

const nameOf = (harness: string) => AGENTS.find((a) => a.harness === harness)?.name ?? harness;
const dayOf = (ts: string) => new Date(ts).toLocaleDateString(undefined, { month: "short", day: "numeric" });

/** How much of the sign-in's quota is left, as the person's runtime last read it. */
function quotaText(saved: MyAgent): string | null {
  const q = saved.quota;
  if (!q || q.state !== "known" || typeof q.remaining_percent !== "number") return null;
  return q.remaining_percent <= 0 ? "out of quota" : `${Math.round(q.remaining_percent)}% of quota left`;
}

/** One line on a person's agent: how it is connected, or what connecting takes. */
export function myAgentLine(a: (typeof MY_AGENTS)[number], saved: MyAgent | undefined, allowed: boolean, org?: string, here?: RuntimeSignIn): string {
  if (saved?.state === "broken") return `${a.vendor} stopped accepting your ${a.what}. Connect it again.`;
  if (saved) {
    return [`Connected with your ${a.what}`, saved.since && `since ${dayOf(saved.since)}`,
      typeof saved.projects === "number" && `used by ${saved.projects} ${saved.projects === 1 ? "project" : "projects"}`,
      quotaText(saved),
      !allowed && org && `not allowed in ${org}`].filter(Boolean).join(" · ");
  }
  if (here) return `Connected in this runtime${here.hint ? ` with a ${a.command ? "token" : "key"} ending ${here.hint}` : ""} · moving to your account`;
  return allowed ? `Use your own ${a.what}` : `${org ?? "This org"} doesn't allow it`;
}

/** A sign-in that an older Quark kept inside the person's runtime, before sign-ins were kept with their account. It still works there. */
export interface RuntimeSignIn { hint?: string | null }

/** Where a person's agents are kept: Quark Cloud's `/v1/me/agents`, reached from the console or from the Quark app. */
export interface MyAgentsClient {
  myAgents: () => Promise<{ agents: MyAgent[]; ready: boolean }>;
  setMyAgent: (kind: string, key: string) => Promise<unknown>;
  removeMyAgent: (kind: string) => Promise<unknown>;
}

/** Quark Cloud's `error.code` on a refusal, however the client carried it. */
const codeOf = (e: unknown): string | null => (e && typeof e === "object" && "code" in e && typeof e.code === "string" ? e.code : null);

export function MyAgents({ policies, org, onChange, testid = "my-agents", client = api, here }: {
  /** The org's choices, to leave out what it doesn't allow. Without them every agent is listed. */
  policies?: AgentPolicy[];
  /** The org those choices are for. */
  org?: string;
  /** After connecting or disconnecting. */
  onChange?: (agents: MyAgent[]) => void;
  testid?: string;
  /** The console's own calls unless the Quark app passes its own. */
  client?: MyAgentsClient;
  /** By agent kind: sign-ins kept only in the runtime the Quark app is looking at. Shown as connected, with a way to save them to the account. */
  here?: Record<string, RuntimeSignIn | undefined>;
}) {
  const toast = useToast();
  const [mine, setMine] = useState<{ agents: MyAgent[]; ready: boolean } | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [connecting, setConnecting] = useState<(typeof MY_AGENTS)[number] | null>(null);
  const [leaving, setLeaving] = useState<(typeof MY_AGENTS)[number] | null>(null);
  const load = useCallback(async () => {
    try { const m = await client.myAgents(); setMine(m); setErr(null); return m.agents; } catch (e) { setErr(e instanceof Error ? e.message : String(e)); return null; }
  }, [client]);
  useEffect(() => { void load(); }, [load]);

  if (err && !mine) return <Banner tone="danger" title="Your agents didn't load.">{err}</Banner>;
  if (!mine) return <div className="rounded-l border border-line bg-surface-1 px-4 py-5"><Spinner label="Loading your agents" /></div>;
  if (!mine.ready) return <EmptyState title="Agents can't be connected here yet">This Quark Cloud has no Quark Cluster to keep them.</EmptyState>;

  const allowed = (harness: string) => !policies || policyFor(policies, harness).allowed;
  const saved = (kind: string) => mine.agents.find((m) => m.kind === kind);
  // What the org allows, and anything already connected even if the org has since turned it off.
  const rows = MY_AGENTS.filter((a) => PROJECT_AGENTS.some((p) => p.harness === a.harness) && (allowed(a.harness) || saved(a.kind) || here?.[a.kind]));
  const changed = async () => { const now = await load(); if (now) onChange?.(now); };

  return (
    <>
      <div className="rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line" data-testid={testid}>
        {rows.map((a) => {
          const s = saved(a.kind);
          const local = s ? undefined : here?.[a.kind];
          return <AgentRow key={a.kind} mode="person" harness={a.harness} name={nameOf(a.harness)} testid={`my-agent-${a.kind}`}
            state={s ? (s.state === "broken" ? "broken" : "connected") : local ? "here" : "none"} status={myAgentLine(a, s, allowed(a.harness), org, local)}
            onConnect={() => setConnecting(a)} onDisconnect={() => setLeaving(a)} />;
        })}
        {rows.length === 0 && <EmptyState title="No agents are allowed yet">{org ? `An admin of ${org} chooses which agents are allowed.` : "An admin chooses which agents are allowed."}</EmptyState>}
      </div>
      {connecting && <ConnectAgent agent={connecting} client={client} onClose={() => setConnecting(null)} connected={changed} moving={!saved(connecting.kind) && !!here?.[connecting.kind]} />}
      <Dialog open={!!leaving} onOpenChange={(o) => { if (!o) setLeaving(null); }} danger testid="disconnect-agent"
        title={`Disconnect ${leaving ? nameOf(leaving.harness) : ""}?`} keep="Keep it connected" action={`Disconnect ${leaving ? nameOf(leaving.harness) : ""}`} running="Disconnecting…"
        consequences={leaving ? ["Agents working with it now stop at their next step.", `Your projects cannot start new work with ${nameOf(leaving.harness)} until you connect again.`, "Quark deletes the stored sign-in."] : undefined}
        onAction={async () => { if (!leaving) return; await client.removeMyAgent(leaving.kind); await changed(); toast(`${nameOf(leaving.harness)} is disconnected`); }} />
    </>
  );
}

/** Connect one agent: paste, check, done. The same dialog reconnects one that stopped working. */
function ConnectAgent({ agent, client, onClose, connected, moving = false }: {
  agent: (typeof MY_AGENTS)[number]; client: MyAgentsClient; onClose: () => void; connected: () => Promise<void>;
  /** It already works from a sign-in kept in this runtime; this saves one to the account instead. */
  moving?: boolean;
}) {
  const name = nameOf(agent.harness);
  const [secret, setSecret] = useState("");
  const [state, setState] = useState<"idle" | "checking" | "error">("idle");
  const [refused, setRefused] = useState<string | null>(null);
  const [done, setDone] = useState(false);
  if (done) {
    return (
      <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} testid="agent-connected" title={`${name} is connected`} action="Done" onAction={() => {}}>
        Connected with your {agent.what}. Every project you run can use it. You can disconnect it any time from Your account.
        {moving && " The runtime drops the older one it kept within five minutes."}
      </Dialog>
    );
  }
  const send = async () => {
    setState("checking"); setRefused(null);
    try {
      await client.setMyAgent(agent.kind, secret.trim());
    } catch (e) {
      // Refused: say why beside the field and keep what was pasted out of sight until it is cleared or replaced.
      const code = codeOf(e);
      setRefused(code === "token_refused"
        ? `${agent.vendor} didn't accept this ${agent.command ? "token" : "key"}. It may have expired or been copied in part. ${agent.command ? "Run the command again and paste the new one." : "Make a new one and paste it."}`
        : code === "agent_not_allowed" ? `Your org doesn't allow ${name}, so it can't be connected.`
        : e instanceof Error ? e.message : String(e));
      setState("error");
      return false;
    }
    await connected();
    setDone(true);
    return false;
  };
  return (
    <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} form testid="connect-agent" title={moving ? `Save ${name} to your account` : `Connect ${name}`} keep="Cancel"
      action={state === "error" ? "Try again" : moving ? "Save to your account" : `Connect ${name}`} running="Saving…" canAct={secret.trim().length > 0} onAction={send}>
      {moving && <p className="m-0">{name} already works here, from a sign-in kept inside this runtime by an earlier Quark. Sign-ins are now kept with your Quark Cloud account instead, and that one moves there by itself within five minutes. To save one now, paste a new {agent.command ? "token" : "key"}.</p>}
      <p className="m-0 text-dim">Quark uses your own {agent.what} for your projects. It is stored sealed, and only your projects can use it.</p>
      {agent.command && (
        <div className="flex flex-col gap-1.5">
          <span className="font-medium">1. On your computer, run</span>
          <CopyField label="Command to run" value={agent.command} />
        </div>
      )}
      <div className="flex flex-col gap-1.5">
        <span className="font-medium">{agent.command ? "2. " : ""}{agent.steps}</span>
        <SecretField label={`Your ${agent.what}`} value={secret} onChange={(v) => { setSecret(v); if (state === "error") { setState("idle"); setRefused(null); } }}
          state={state} error={refused} testid="connect-secret" />
      </div>
    </Dialog>
  );
}
