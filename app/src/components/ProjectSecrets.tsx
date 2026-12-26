// Project Settings > Connections > Secrets: the project's custom secrets as rows, with Add, Replace value,
// Edit and Remove. Rules and helpers live in ../secrets.
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { api, ApiError } from "../api";
import {
  clashWith, envProblem, hostMatches, hostProblem, oldCopiesText, PLACE, PRESETS, secretsOffText, SENT_AS, sentAsOf, usedLine, workerSees,
  type NewSecret, type ProjectSecret, type ProjectSecrets as Data, type SentAs,
} from "../secrets";
import { Banner, Button, Dialog, Field, Icon, IconButton, Menu, OptionCards, SecretField, Select, StatePill, TextInput, TokenInput, useToast } from "../ui";

/** Why the project's secret was refused, in words for the form. */
function refusal(e: unknown): string {
  const code = e instanceof ApiError ? e.code : null;
  if (code === "clash") return "Another secret of this project already goes in that header to one of these hosts. The edge can send only one.";
  if (code === "not_allowed") return "Your org doesn't allow custom secrets.";
  if (code === "value_mode_not_allowed") return "Your org doesn't allow giving workers the real value.";
  if (code === "host_not_allowed") return "Your org doesn't allow secrets for one of these hosts.";
  return e instanceof Error ? e.message : String(e);
}

function usedAgo(iso?: string | null): string {
  if (!iso) return "not used yet";
  const min = Math.round((Date.now() - Date.parse(iso)) / 60000);
  if (min < 1) return "used just now";
  if (min < 60) return `used ${min} min ago`;
  if (min < 60 * 24) return `used ${Math.round(min / 60)} h ago`;
  return `used ${new Date(iso).toLocaleDateString(undefined, { month: "short", day: "numeric" })}`;
}

const rowClass = "flex min-h-[56px] min-w-0 flex-wrap items-center gap-x-3 gap-y-2 px-3 py-2";
const box = "flex flex-col rounded-m border border-line [&>*+*]:border-t [&>*+*]:border-line";

export function ProjectSecrets({ pid, projectName }: { pid: string; projectName: string }) {
  const toast = useToast();
  const [data, setData] = useState<Data | null>(null);
  const [failed, setFailed] = useState(false);
  const [editing, setEditing] = useState<{ secret: ProjectSecret | null; preset?: string; valueOnly?: boolean } | null>(null);
  const [removing, setRemoving] = useState<ProjectSecret | null>(null);
  const load = useCallback(async () => {
    try { setData(await api.projectSecrets(pid)); setFailed(false); } catch { setFailed(true); }
  }, [pid]);
  useEffect(() => { void load(); }, [load]);

  if (failed) return <span className="font-sans text-s text-dim">This Quark can't keep secrets yet.</span>;
  if (!data) return <span className="font-sans text-s text-dim">Loading…</span>;
  const local = data.where === "local";
  const { storage } = data;
  // A secret at the edge needs no store here, but the daemon takes none while its own is off.
  const off = !!storage && !storage.place;
  const oldCopies = oldCopiesText(storage?.old_copies);

  return (
    <div className="flex flex-col gap-2.5 font-sans" data-testid="project-secrets">
      {!data.rules.allowed && <Banner tone="neutral" title="Your org doesn't allow custom secrets.">An admin can turn them on in the console, under Connections.</Banner>}
      {off && <Banner tone="neutral" title="This Quark doesn't store secrets." testid="secrets-off">{secretsOffText(storage.off)}</Banner>}
      {storage?.problem && <Banner tone="warn" title="Workers that need a secret Quark can't read don't start." testid="secrets-problem">{`${storage.problem[0].toUpperCase()}${storage.problem.slice(1)}.`}</Banner>}
      {data.rules.allowed && !off && data.secrets.length === 0 && (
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
        <div className={box} data-testid="secrets">
          {data.secrets.map((s) => (
            <div key={s.id} className={rowClass} data-testid="secret">
              <span className="grid size-7 flex-none place-items-center text-dim"><Icon name="lock" size={18} /></span>
              <div className="flex min-w-[200px] flex-1 flex-col">
                <span className="flex min-w-0 items-baseline gap-2"><span className="truncate font-semibold">{s.name}</span><span className="truncate font-mono text-s text-dim">{s.env}</span></span>
                <span className="text-s text-dim wrap-anywhere">{[usedLine(s), s.kept_in ? `kept in ${PLACE[s.kept_in]}` : null, usedAgo(s.last_used)].filter(Boolean).join(" · ")}</span>
              </div>
              {!off && <div className="ml-auto flex max-w-full flex-wrap items-center justify-end gap-2">
                {s.mode === "edge" ? <StatePill state="done" label="Added at the edge" /> : <StatePill state="warn" label={local || data.rules.value_mode ? "Real value" : "Off: real value not allowed"} />}
                <Button kind="quiet" onClick={() => setEditing({ secret: s, valueOnly: true })} aria-label={`Replace the value of ${s.name}`}>Replace value</Button>
                <Menu label={`More for ${s.name}`} align="end" groups={[
                  { actions: [{ label: "Edit…", testid: "secret-edit", onSelect: () => setTimeout(() => setEditing({ secret: s }), 0) }] },
                  { actions: [{ label: `Remove ${s.name}…`, danger: true, testid: "secret-remove", onSelect: () => setTimeout(() => setRemoving(s), 0) }] },
                ]} trigger={<IconButton label={`More for ${s.name}`}><Icon name="more" size={16} /></IconButton>} />
              </div>}
            </div>
          ))}
          {data.rules.allowed && !off && (
            <div className="flex items-center px-3 py-2">
              <Button kind="quiet" onClick={() => setEditing({ secret: null })} data-testid="secret-add"><Icon name="plus" size={14} />Add a secret</Button>
            </div>
          )}
        </div>
      )}
      {oldCopies && <span className="text-s text-dim" data-testid="secrets-old-copies">{oldCopies}</span>}
      {editing && (
        <SecretDialog pid={pid} projectName={projectName} secret={editing.secret} preset={editing.preset} valueOnly={editing.valueOnly} data={data}
          onClose={() => setEditing(null)}
          saved={async (name, added) => { await load(); toast(added ? `${name} is added` : `${name} is saved`); }} />
      )}
      <Dialog open={!!removing} onOpenChange={(o) => { if (!o) setRemoving(null); }} danger testid="remove-secret"
        title={`Remove ${removing?.name ?? ""} from ${projectName}?`} keep="Keep it" action={`Remove ${removing?.name ?? ""}`} running="Removing…"
        consequences={removing ? [`Workers ${projectName} starts from now on don't get ${removing.env}.`, removing.mode === "edge" ? `Requests to ${removing.hosts.join(", ")} stop carrying it within a minute.` : "Workers already running keep the value until they end.", "Quark deletes the stored value. Other projects' secrets don't change."] : undefined}
        onAction={async () => { if (!removing) return; await api.removeProjectSecret(pid, removing.id); await load(); toast(`${removing.name} is removed`); }} />
    </div>
  );
}

/** Add a secret, edit one, or replace its value. */
function SecretDialog({ pid, projectName, secret, preset, valueOnly, data, onClose, saved }: {
  pid: string; projectName: string; secret: ProjectSecret | null; preset?: string; valueOnly?: boolean; data: Data;
  onClose: () => void; saved: (name: string, added: boolean) => Promise<void>;
}) {
  const { rules, secrets: all } = data;
  const local = data.where === "local";
  const keptIn = PLACE[data.storage?.place ?? "keychain"];
  const start = PRESETS.find((p) => p.id === preset);
  const [from, setFrom] = useState(start?.id ?? (secret ? "custom" : ""));
  const [name, setName] = useState(secret?.name ?? start?.name ?? "");
  const [env, setEnv] = useState(secret?.env ?? start?.env ?? "");
  const [hosts, setHosts] = useState<string[]>(secret?.hosts ?? start?.hosts ?? []);
  const [sent, setSent] = useState<SentAs>(secret ? sentAsOf(secret.header, secret.prefix) : start?.sent ?? "bearer");
  const [header, setHeader] = useState(secret?.header ?? "");
  const [prefix, setPrefix] = useState(secret?.prefix ?? "");
  const [mode, setMode] = useState<"edge" | "value">(local ? "value" : secret?.mode ?? "edge");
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
  const edge = mode === "edge";
  const badHost = hosts.map(hostProblem).find(Boolean) ?? null;
  const notAllowedHost = rules.hosts ? hosts.find((x) => !hostMatches(x.replace(/^\*\./, ""), rules.hosts!)) : undefined;
  const blockedHost = hosts.find((x) => hostMatches(x.replace(/^\*\./, ""), rules.blocked));
  const clash = clashWith({ id: secret?.id, hosts, header: h, mode }, all);
  const envBad = envProblem(env) ?? (all.some((o) => o.id !== secret?.id && o.env === env) ? `${projectName} already has a secret in ${env}.` : null);
  const problems = valueOnly ? [] : [
    envBad,
    edge && hosts.length === 0 ? "Add at least one host." : null,
    edge ? badHost : null, edge && notAllowedHost ? `Your org doesn't allow secrets for ${notAllowedHost}.` : null,
    edge && blockedHost ? `Your org blocks secrets for ${blockedHost}.` : null,
    edge && sent === "other" && !/^[A-Za-z0-9-]{1,64}$/.test(h) ? "Name the header your tool sends the key in." : null,
    clash ? `${clash.name} already goes in ${clash.header} to ${clash.hosts.join(", ")}. The edge can send only one value there.` : null,
  ].filter(Boolean) as string[];
  const ready = (!secret || valueOnly ? value.trim().length > 0 : true) && (valueOnly || name.trim().length > 0) && problems.length === 0;
  const show = useMemo(() => workerSees(env, mode, value, secret?.hint), [env, mode, value, secret?.hint]);

  const title = valueOnly ? `Replace the value of ${secret?.name}?` : secret ? `Edit ${secret.name}` : `Add a secret to ${projectName}`;
  return (
    <Dialog open onOpenChange={(o) => { if (!o) onClose(); }} form testid="secret-dialog" title={title} keep="Cancel"
      action={valueOnly ? "Replace value" : secret ? "Save" : `Add ${name.trim() || "secret"}`} running="Saving…" canAct={ready}
      onAction={async () => {
        setRefused(null);
        const body: NewSecret = valueOnly && secret
          ? { name: secret.name, env: secret.env, hosts: secret.hosts, header: secret.header, prefix: secret.prefix, mode: secret.mode, value: value.trim() }
          : { name: name.trim(), env, hosts: edge ? hosts.map((x) => x.trim().toLowerCase()) : [], header: edge ? h : "", prefix: edge ? pre : "", mode,
              ...(value.trim() ? { value: value.trim() } : {}) };
        try { await api.setProjectSecret(pid, body, secret?.id); } catch (e) { setRefused(refusal(e)); return false; }
        await saved(body.name, !secret);
      }}>
      {valueOnly ? (
        <p className="m-0 text-dim">{projectName}'s workers keep using {secret?.env}. {secret?.mode === "edge" ? "Requests use the new value within a minute; the old one is deleted." : "Workers started from now on get the new value."}</p>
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
          <div className="grid grid-cols-[repeat(auto-fit,minmax(200px,1fr))] gap-4">
            <Field label="Name" hint="Shown to you and to the project's agents.">
              <TextInput value={name} placeholder="Hugging Face" onChange={(e) => setName(e.target.value)} data-testid="secret-name" />
            </Field>
            <Field label="Variable" hint="The environment variable your tool reads." error={env && envBad ? envBad : undefined}>
              <TextInput mono value={env} placeholder="HF_TOKEN" invalid={!!(env && envBad)} onChange={(e) => setEnv(e.target.value.toUpperCase())} data-testid="secret-env" />
            </Field>
          </div>
          {local ? (
            <Banner tone="info" title="Workers get the real value.">
              Local projects have no edge to add the key on the way out, so the agent can read it. Quark keeps it in {keptIn} and hides it in transcripts.
            </Banner>
          ) : (
            <Field label="How agents get it" group>
              <OptionCards name="secret-mode" value={mode} onChange={setMode} options={[
                { value: "edge", label: "Added at the edge (recommended)", description: "Workers get a stand-in. Quark adds the real key on requests to the hosts below, so the agent never sees it." },
                ...(rules.value_mode || mode === "value" ? [{ value: "value" as const, label: "Real value in the worker", description: "For tools that sign with the key, put it in a URL, or use it offline. Weaker: the agent can read it." }] : []),
              ]} />
            </Field>
          )}
          {!local && mode === "value" && (
            <Banner tone="danger" title="The agent can read this value.">
              It can print it, send it to its model provider or post it anywhere the project can reach. Quark hides it in the transcripts and logs it keeps, nothing more. Use it only for keys you can revoke.
            </Banner>
          )}
          {edge && (
            <>
              <Field label="Allowed hosts" hint="The key is added only on requests to these. *.example.com covers its subdomains." error={hosts.length ? badHost ?? undefined : undefined}>
                <TokenInputLite hosts={hosts} setHosts={setHosts} />
              </Field>
              <div className="grid grid-cols-[repeat(auto-fit,minmax(200px,1fr))] gap-4">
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
        </>
      )}
      <div className="flex flex-col gap-1.5">
        <span className="font-medium">{secret ? "New value" : "Value"}</span>
        <SecretField label={`The value of ${name || "the secret"}`} value={value} onChange={(v) => { setValue(v); setRefused(null); }} state={refused ? "error" : "idle"} error={refused} testid="secret-value" />
        <span className="text-s text-dim">{secret && !valueOnly ? "Leave it empty to keep the saved value. " : ""}{local ? `Kept in ${keptIn}, for this project only.` : (edge ? "Sealed at your Quark Cluster's edge, for this project only." : "Kept sealed by your Quark Cluster, for this project only.")} You won't see it again.</span>
      </div>
      {!valueOnly && (
        <div className="flex flex-col gap-1 rounded-m border border-line bg-surface-1 px-3 py-2.5" data-testid="secret-preview">
          <span className="text-xs font-semibold tracking-[0.04em] text-faint uppercase">What a worker sees</span>
          <code className="font-mono text-s wrap-anywhere">{show}</code>
          <span className="text-s text-dim">{edge ? `A stand-in. On its way to an allowed host it becomes ${projectName}'s key; anywhere else it signs in to nothing.` : `The real value, in the environment of ${projectName}'s workers only.`}</span>
        </div>
      )}
      {problems.filter((x) => x !== envBad).length > 0 && hosts.length > 0 && <p className="m-0 text-s text-danger-fg" role="alert">{problems.filter((x) => x !== envBad)[0]}</p>}
    </Dialog>
  );
}

function TokenInputLite({ hosts, setHosts }: { hosts: string[]; setHosts: (h: string[]) => void }) {
  return <TokenInput value={hosts} onChange={setHosts} valid={(x) => !hostProblem(x)} label="Allowed hosts" placeholder="api.example.com" testid="secret-hosts" />;
}
