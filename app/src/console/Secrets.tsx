// Custom secrets, the org's side: whether members may add them to their projects, whether the weaker
// "real value" mode is allowed, and which hosts secrets may go to. Members add secrets in each project's
// Settings in the app; the rules and helpers are in ../secrets.
import React, { useCallback, useEffect, useState } from "react";
import { Button, Dialog, Field, OptionCards, StatePill, Toggle, TokenInput, useToast } from "../ui";
import { hostProblem } from "../secrets";
import { api, type CloudOrg, type SecretPolicy } from "./api";

const rowClass = "flex min-h-[60px] min-w-0 flex-wrap items-center gap-x-3 gap-y-2 px-4 py-2.5";
const box = "rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line";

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
  const counts = typeof p.secrets === "number" ? `${p.secrets} ${p.secrets === 1 ? "secret" : "secrets"} in ${p.projects ?? 0} ${p.projects === 1 ? "project" : "projects"}${p.value_secrets ? ` · ${p.value_secrets} with the real value` : ""}` : null;

  return (
    <section className="flex flex-col gap-2.5" aria-labelledby="conn-secrets">
      <div className="flex flex-wrap items-baseline gap-x-2.5 gap-y-1">
        <h2 id="conn-secrets" className="m-0 text-[15px] leading-[1.4] font-semibold">Custom secrets</h2>
        <span className="text-s text-dim">Keys projects keep for tools Quark has no connection for. You never see their values.</span>
      </div>
      <div className={box} data-testid="secret-policy">
        <div className={rowClass}>
          <div className="flex min-w-[200px] flex-1 flex-col">
            <span className="font-semibold">Projects can keep custom secrets</span>
            <span className="text-s text-dim">{p.allowed ? counts ?? "On" : "Off. Projects' secrets stop reaching their workers within a minute."}</span>
          </div>
          <Toggle checked={p.allowed} label="Projects can keep custom secrets" testid="policy-allowed"
            onCheckedChange={(on) => void save({ allowed: on }, on ? "Projects can keep custom secrets" : "Custom secrets are off")} />
        </div>
        <div className={rowClass}>
          <div className="flex min-w-[200px] flex-1 flex-col">
            <span className="font-semibold">Secrets as environment variables</span>
            <span className="text-s text-dim">{p.value_mode ? "Allowed. Any CLI or library can use them, and so can agents." : "Not allowed: projects can only add secrets at the edge. Ones already kept as variables stay off until switched."}</span>
          </div>
          <Toggle checked={p.value_mode} disabled={!p.allowed} label="Allow secrets as environment variables" testid="policy-value"
            onCheckedChange={(on) => void save({ value_mode: on }, on ? "Secrets as environment variables are allowed" : "Projects can only add secrets at the edge")} />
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
