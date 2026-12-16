// Console: an org's telemetry. Admins set the policy on Org settings: the level members start at,
// the least they may choose (agreeing to it is required to use the org) and the most. Every
// member is shown the org's telemetry notice when they join, and again when the required level
// rises; until they agree to a required level, their projects don't open. Each person picks their
// own level, inside the policy, on Your account. (docs/configuration/telemetry.md)
import React, { useCallback, useEffect, useState } from "react";
import { Banner, Button, Dialog, Field, Select, useToast } from "../ui";
import { applyTelemetry } from "../analytics";
import { LEVELS, levelLabel } from "../telemetryLevels";
import { api, type CloudOrg, type OrgTelemetry, type TelemetryLevelName } from "./api";
import { SectionHead } from "./kit";

/** PostHog's US cloud, where Quark's analytics go. */
const HOST = "https://us.i.posthog.com";

/** Product analytics in the console, at the person's level in this org, as them in the org. */
export function consoleAnalytics(t: OrgTelemetry, user: string, org: string) {
  const level = t.enabled === false ? "off" : t.me.level;
  applyTelemetry({ level, effective: level, limit: null, host: HOST, install_id: user }, { surface: "console", user, org });
}

const RANK: Record<TelemetryLevelName, number> = { off: 0, usage: 1, content: 2 };

/** Whether a policy is in order: required ≤ default ≤ highest. */
export function policyOk(p: { default: TelemetryLevelName; floor: TelemetryLevelName; max: TelemetryLevelName }): boolean {
  return RANK[p.floor] <= RANK[p.default] && RANK[p.default] <= RANK[p.max];
}

/** The levels a member may pick in a policy. */
export function allowedLevels(p: { floor: TelemetryLevelName; max: TelemetryLevelName }): TelemetryLevelName[] {
  return LEVELS.map((l) => l.value).filter((v) => RANK[v] >= RANK[p.floor] && RANK[v] <= RANK[p.max]);
}

/** What the org's notice says is collected, in lines. */
export function noticeLines(t: OrgTelemetry): string[] {
  const p = t.policy;
  const lines = [`Your projects in this org share ${levelLabel(t.me.level).toLowerCase()} with Quark: ${LEVELS.find((l) => l.value === t.me.level)?.description ?? ""}`];
  if (p.floor !== "off") lines.push(`This org requires at least ${levelLabel(p.floor).toLowerCase()} to use it.`);
  lines.push(p.floor === p.max
    ? "The org sets this level; you can't change it."
    : `You can choose between ${levelLabel(p.floor).toLowerCase()} and ${levelLabel(p.max).toLowerCase()} on Your account.`);
  lines.push("Data goes to PostHog's US cloud, the analytics service Quark uses. Projects on your own computer follow your own setting, not this org's.");
  return lines;
}

/** Org settings: the telemetry policy. Admins. */
export function TelemetryPolicy({ org }: { org: CloudOrg }) {
  const toast = useToast();
  const [t, setT] = useState<OrgTelemetry | null>(null);
  const [draft, setDraft] = useState<OrgTelemetry["policy"] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  useEffect(() => {
    api.telemetry(org.id).then((v) => { setT(v); setDraft(v.policy); }).catch((e) => setErr(e instanceof Error ? e.message : String(e)));
  }, [org.id]);
  if (!t || !draft) return err ? <Banner tone="danger" title="The telemetry policy didn't load.">{err}</Banner> : null;
  const dirty = draft.default !== t.policy.default || draft.floor !== t.policy.floor || draft.max !== t.policy.max;
  const raises = RANK[draft.floor] > RANK[t.policy.floor];
  const pick = (k: "default" | "floor" | "max", label: string, hint: string) => (
    <div className="min-w-[180px] flex-1">
      <Field label={label} hint={hint}>
        <Select value={draft[k]} onValueChange={(v) => setDraft({ ...draft, [k]: v as TelemetryLevelName })} aria-label={label} testid={`telemetry-${k}`}>
          {LEVELS.map((l) => <option key={l.value} value={l.value}>{l.label}</option>)}
        </Select>
      </Field>
    </div>
  );
  const save = async () => {
    setSaving(true);
    try {
      const v = await api.setTelemetryPolicy(org.id, { default: draft.default, floor: draft.floor, max: draft.max });
      setT(v); setDraft(v.policy); setErr(null); toast("Telemetry policy saved");
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); } finally { setSaving(false); }
  };
  return (
    <section className="flex flex-col gap-2.5" aria-labelledby="set-telemetry" data-testid="telemetry-policy">
      <SectionHead id="set-telemetry" note="What this org's projects share with Quark to improve it.">Telemetry</SectionHead>
      <div className="flex flex-col gap-3 rounded-l border border-line bg-surface-1 px-4 py-3">
        {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}
        {t.enabled === false && <Banner tone="info" title="This Quark Cloud collects no telemetry.">Its operator turned telemetry off, so nothing is sent whatever the policy says.</Banner>}
        <div className="flex flex-wrap items-start gap-3">
          {pick("default", "Default", "What new members start at.")}
          {pick("floor", "Required", "The least anyone may choose. Members must agree to it to use the org.")}
          {pick("max", "Highest allowed", "The most anyone may choose.")}
        </div>
        <ul className="m-0 flex list-none flex-col gap-1 p-0 text-s text-dim">
          {LEVELS.map((l) => <li key={l.value}><span className="font-semibold text-fg">{l.label}:</span> {l.description}</li>)}
        </ul>
        {!policyOk(draft) && <Banner tone="danger" title="That order doesn't work.">The required level must be at most the default, and the default at most the highest allowed.</Banner>}
        {policyOk(draft) && raises && <Banner tone="info" title="Members will be asked to agree.">Everyone who hasn't agreed to {levelLabel(draft.floor).toLowerCase()} sees the org's telemetry notice, and can't open their projects until they agree.</Banner>}
        <div className="flex items-center gap-3">
          <Button kind="primary" disabled={!dirty || !policyOk(draft) || saving} onClick={() => void save()} data-testid="telemetry-save">{saving ? "Saving…" : "Save policy"}</Button>
          {t.policy.set_by && <span className="text-s text-dim">Last set by {t.policy.set_by}.</span>}
        </div>
      </div>
    </section>
  );
}

/**
 * The org's telemetry notice: shown when a member joins, and again when the required level rises
 * past what they agreed to. Agreeing records it; while a required level isn't agreed to, Quark
 * Cloud opens none of their projects.
 */
export function TelemetryNotice({ org, user }: { org: CloudOrg; user: string }) {
  const [t, setT] = useState<OrgTelemetry | null>(null);
  const [open, setOpen] = useState(false);
  useEffect(() => {
    let live = true;
    api.telemetry(org.id).then((v) => {
      if (!live) return;
      setT(v); setOpen(v.me.notice_due); consoleAnalytics(v, user, org.id);
    }).catch(() => {});
    return () => { live = false; };
  }, [org.id, user]);
  if (!t) return null;
  const required = t.me.agreement_required;
  return (
    <>
      {required && !open && (
        <div data-testid="telemetry-agree-banner">
          <Banner tone="info" title={`${org.name} requires telemetry you haven't agreed to.`} action={<Button onClick={() => setOpen(true)}>Read and agree</Button>}>
            Your projects in this org won't open until you agree.
          </Banner>
        </div>
      )}
      <Dialog open={open} onOpenChange={setOpen} testid="telemetry-notice" title={`What ${org.name} shares with Quark`}
        keep={required ? "Not now" : undefined} action={required ? "I agree" : "Got it"} running="Saving…"
        onAction={async () => { const v = await api.agreeTelemetry(org.id); setT(v); consoleAnalytics(v, user, org.id); }}>
        <ul className="m-0 flex list-disc flex-col gap-1.5 pl-5 text-dim">
          {noticeLines(t).map((l, i) => <li key={i}>{l}</li>)}
        </ul>
      </Dialog>
    </>
  );
}

/** Your account: your telemetry level in each org, inside its policy. */
export function MyTelemetry({ orgs }: { orgs: CloudOrg[] }) {
  const toast = useToast();
  const [all, setAll] = useState<Record<string, OrgTelemetry>>({});
  const [err, setErr] = useState<string | null>(null);
  const load = useCallback(() => {
    void Promise.all(orgs.map((o) => api.telemetry(o.id).then((t) => [o.id, t] as const).catch(() => null)))
      .then((rows) => setAll(Object.fromEntries(rows.filter((r): r is readonly [string, OrgTelemetry] => !!r))));
  }, [orgs]);
  useEffect(load, [load]);
  const choose = async (o: CloudOrg, v: string) => {
    try {
      const t = await api.setMyTelemetry(o.id, v === "default" ? null : v as TelemetryLevelName);
      setAll((a) => ({ ...a, [o.id]: t })); setErr(null); toast(`Telemetry for ${o.name} saved`);
    } catch (e) { setErr(e instanceof Error ? e.message : String(e)); }
  };
  return (
    <section id="telemetry" className="flex scroll-mt-6 flex-col gap-2.5" aria-labelledby="acc-telemetry" data-testid="my-telemetry">
      <SectionHead id="acc-telemetry" note="What your projects in each org share with Quark, within what the org allows.">Telemetry</SectionHead>
      {err && <Banner tone="danger" title="That didn't work.">{err}</Banner>}
      <div className="rounded-l border border-line bg-surface-1 [&>*+*]:border-t [&>*+*]:border-line">
        {orgs.map((o) => {
          const t = all[o.id];
          if (!t) return null;
          const levels = allowedLevels(t.policy);
          return (
            <div key={o.id} className="flex flex-wrap items-center gap-x-4 gap-y-2 px-4 py-3" data-testid={`my-telemetry-${o.id}`}>
              <div className="flex min-w-[220px] flex-1 flex-col gap-0.5">
                <span className="font-semibold wrap-anywhere">{o.name}</span>
                <span className="text-s text-dim">{levels.length === 1 ? `${o.name} sets this level.` : `${o.name} allows ${levelLabel(t.policy.floor).toLowerCase()} to ${levelLabel(t.policy.max).toLowerCase()}.`}</span>
              </div>
              <div className="w-[220px]">
                <Select value={t.me.chosen ?? "default"} onValueChange={(v) => void choose(o, v)} disabled={levels.length === 1} aria-label={`Telemetry for ${o.name}`} testid={`my-telemetry-select-${o.id}`}>
                  <option value="default">{`Org default (${levelLabel(t.policy.default)})`}</option>
                  {levels.map((l) => <option key={l} value={l}>{levelLabel(l)}</option>)}
                </Select>
              </div>
            </div>
          );
        })}
      </div>
    </section>
  );
}
