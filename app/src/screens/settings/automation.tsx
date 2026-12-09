// Settings › Notifications and automation: trigger rules (a condition, then an action) and what
// reaches you while you are away or quiet (per kind of event: wake the coordinator, and how you
// hear). Built from the shared form parts; the coordinator's inbox lives on the Agents tab.
import React, { useEffect, useState } from "react";
import {
  api, AwayOccasion, AwayPosture, AwayReach, AwayRoute, ProjectAutomation, TriggerAction, TriggerCondition, TriggerRule,
} from "../../api";
import { errText } from "../../util";
import {
  Badge, Button, Field, FieldHint, Form, FormActions, FormError, SegmentedControl, Select, TextArea, TextInput, Toggle,
} from "../../ui";

const POSTURES: AwayPosture[] = ["present", "away", "quiet"];
const OCCASIONS: [AwayOccasion, string][] = [
  ["progress", "Progress"], ["paused", "Paused"], ["stale", "Stale worker"], ["done", "Done"],
  ["decision", "Decision"], ["blocked", "Blocked"], ["failed", "Failed"], ["inbound", "Inbound message"],
  ["trigger_fired", "Trigger fired"], ["trigger_failed", "Trigger failed"],
];
const REACH: [AwayReach, string][] = [["notify", "Tell me now"], ["digest", "Add to the digest"], ["hold", "Hold for my return"], ["silent", "Don't tell me"]];
const cap = (s: string) => s[0].toUpperCase() + s.slice(1);

export function TriggerRules({ pid, rules, reload }: { pid: string; rules: TriggerRule[]; reload: () => Promise<void> }) {
  const [editing, setEditing] = useState<TriggerRule | "new" | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const run = async (f: () => Promise<unknown>) => {
    setErr(null);
    try { await f(); await reload(); } catch (e) { setErr(errText(e)); }
  };
  return (
    <div className="flex flex-col gap-3" data-testid="automation-rules">
      {rules.length ? (
        <ul className="m-0 flex list-none flex-col gap-2 p-0">{rules.map((r) => (
          <li key={r.id} data-testid="automation-rule"
            className="flex flex-wrap items-center gap-x-3 gap-y-1.5 rounded-m border border-line bg-surface-2 px-3 py-2">
            <Toggle checked={r.enabled} label={`Rule ${r.id} enabled`}
              onCheckedChange={(on) => void run(() => api.putTriggerRule(pid, r.id, { ...r, enabled: on }))} />
            <div className="flex min-w-0 flex-[1_1_240px] flex-col gap-0.5">
              <span className="font-sans text-control text-fg">
                <span className="font-mono">{r.id}</span> <span className="text-dim">{describeWhen(r.when)}, then {describeThen(r.then)}</span>
              </span>
              {r.description && <span className="font-sans text-s text-dim">{r.description}</span>}
            </div>
            <span className="font-mono text-xs tabular-nums text-dim" data-testid="automation-rule-fires">
              {r.fires === 1 ? "1 fire" : `${r.fires} fires`}{r.once ? ", once" : ""}
            </span>
            <Button kind="quiet" onClick={() => setEditing(r)}>Edit</Button>
            <Button kind="quiet" onClick={() => void run(() => api.deleteTriggerRule(pid, r.id))}>Delete</Button>
          </li>))}
        </ul>
      ) : <p className="m-0 font-sans text-s text-dim">No rules yet.</p>}
      {editing ? (
        <RuleForm key={editing === "new" ? "" : editing.id} rule={editing === "new" ? null : editing}
          onCancel={() => setEditing(null)}
          onSave={async (id, put) => { await api.putTriggerRule(pid, id, put); setEditing(null); await reload(); }} />
      ) : <div><Button data-testid="automation-add-rule" onClick={() => setEditing("new")}>Add rule</Button></div>}
      {err && <FormError>{err}</FormError>}
      <FieldHint>Actions are deterministic; anything that needs judgment wakes the coordinator. Commands run without a shell.</FieldHint>
    </div>
  );
}

const lines = (s: string) => s.split("\n").map((l) => l.trim()).filter(Boolean);
const str = (v: unknown) => (typeof v === "string" ? v : v == null ? "" : String(v));

function RuleForm({ rule, onCancel, onSave }: {
  rule: TriggerRule | null; onCancel: () => void; onSave: (id: string, put: Parameters<typeof api.putTriggerRule>[2]) => Promise<void>;
}) {
  const [id, setId] = useState(rule?.id ?? "");
  const [description, setDescription] = useState(rule?.description ?? "");
  const [once, setOnce] = useState(rule?.once ?? false);
  const [when, setWhen] = useState<TriggerCondition>(rule?.when ?? { source: "event", kind: "" });
  const [then, setThen] = useState<TriggerAction>(rule?.then ?? { do: "wake", note: "" });
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const w = (k: string, v: unknown) => setWhen({ ...when, [k]: v });
  const t = (k: string, v: unknown) => setThen({ ...then, [k]: v });
  const save = async () => {
    setBusy(true); setErr(null);
    try { await onSave(id.trim(), { description, once, enabled: rule?.enabled ?? true, when, then }); } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  const expect = when.expect as { op: string; value: string } | undefined;
  return (
    <Form noValidate data-testid="automation-rule-form" className="rounded-m border border-line bg-surface-2 p-4"
      onSubmit={(e) => { e.preventDefault(); if (id.trim()) void save(); }}>
      <div className="grid grid-cols-[repeat(auto-fit,minmax(220px,1fr))] gap-4">
        <Field label="Id"><TextInput aria-label="Rule id" mono value={id} disabled={!!rule} onChange={(e) => setId(e.target.value)} placeholder="nightly-check" /></Field>
        <Field label="Description"><TextInput aria-label="Rule description" value={description} onChange={(e) => setDescription(e.target.value)} /></Field>
      </div>
      <Field label="When">
        <Select aria-label="Condition" value={when.source} onValueChange={(v) => setWhen(fresh(v as TriggerCondition["source"]))}>
          <option value="event">An event is recorded</option>
          <option value="every">Every interval</option>
          <option value="at">At a time</option>
          <option value="command">A command succeeds</option>
        </Select>
      </Field>
      {when.source === "event" && <div className="grid grid-cols-[repeat(auto-fit,minmax(220px,1fr))] gap-4">
        <Field label="Event kind"><TextInput aria-label="Event kind" mono value={str(when.kind)} placeholder="worker.message or pr.*" onChange={(e) => w("kind", e.target.value)} /></Field>
        <Field label="Task"><TextInput aria-label="Event task" mono value={str(when.task)} placeholder="any" onChange={(e) => w("task", e.target.value || undefined)} /></Field>
      </div>}
      {when.source === "every" && <Field label="Seconds"><TextInput aria-label="Interval seconds" type="number" min={1} mono value={str(when.secs)} onChange={(e) => w("secs", Number(e.target.value))} /></Field>}
      {when.source === "at" && <Field label="Time (RFC 3339)"><TextInput aria-label="At time" mono value={str(when.at)} placeholder="2026-10-08T09:00:00Z" onChange={(e) => w("at", e.target.value)} /></Field>}
      {when.source === "command" && <>
        <Field label="Command, one argument per line"><TextArea aria-label="Condition command" mono rows={3}
          value={((when.argv as string[] | undefined) ?? []).join("\n")} onChange={(e) => w("argv", lines(e.target.value))} /></Field>
        <div className="grid grid-cols-[repeat(auto-fit,minmax(220px,1fr))] gap-4">
          <Field label="Poll every (seconds)"><TextInput aria-label="Poll seconds" type="number" min={1} mono value={str(when.interval_secs ?? 60)} onChange={(e) => w("interval_secs", Number(e.target.value))} /></Field>
          <Field label="Output">
            <Select aria-label="Expected output" value={expect?.op ?? ""} onValueChange={(v) => w("expect", v ? { op: v, value: expect?.value ?? "" } : undefined)}>
              <option value="">Any (exit 0 is enough)</option>
              <option value="equals">Equals</option>
              <option value="differs">Differs from</option>
            </Select>
          </Field>
        </div>
        {expect && <Field label="Text"><TextInput aria-label="Expected text" mono value={expect.value} onChange={(e) => w("expect", { ...expect, value: e.target.value })} /></Field>}
      </>}
      <Field label="Then">
        <Select aria-label="Action" value={then.do} onValueChange={(v) => setThen(freshAction(v as TriggerAction["do"]))}>
          <option value="wake">Wake the coordinator</option>
          <option value="inbox">Leave an inbox note</option>
          <option value="steer">Steer a task</option>
          <option value="command">Run a command</option>
        </Select>
      </Field>
      {then.do === "wake" && <Field label="Note"><TextInput aria-label="Wake note" value={str(then.note)} onChange={(e) => t("note", e.target.value)} /></Field>}
      {then.do === "inbox" && <Field label="Note"><TextInput aria-label="Inbox note" value={str(then.body)} onChange={(e) => t("body", e.target.value)} /></Field>}
      {then.do === "steer" && <div className="grid grid-cols-[repeat(auto-fit,minmax(220px,1fr))] gap-4">
        <Field label="Task"><TextInput aria-label="Steer task" mono value={str(then.task)} onChange={(e) => t("task", e.target.value)} /></Field>
        <Field label="Message"><TextInput aria-label="Steer text" value={str(then.text)} onChange={(e) => t("text", e.target.value)} /></Field>
      </div>}
      {then.do === "command" && <Field label="Command, one argument per line"><TextArea aria-label="Action command" mono rows={3}
        value={((then.argv as string[] | undefined) ?? []).join("\n")} onChange={(e) => t("argv", lines(e.target.value))} /></Field>}
      <div className="flex items-center gap-2.5 font-sans text-control text-fg">
        <Toggle checked={once} onCheckedChange={setOnce} label="Fire once" /> Fire once, then turn off
      </div>
      {err && <FormError testid="automation-rule-error">{err}</FormError>}
      <FormActions>
        <Button kind="quiet" type="button" onClick={onCancel}>Cancel</Button>
        <Button kind="primary" type="submit" disabled={busy || !id.trim()}>Save rule</Button>
      </FormActions>
    </Form>
  );
}

function fresh(source: TriggerCondition["source"]): TriggerCondition {
  switch (source) {
    case "event": return { source, kind: "" };
    case "every": return { source, secs: 3600 };
    case "at": return { source, at: "" };
    case "command": return { source, argv: [] };
  }
}
function freshAction(d: TriggerAction["do"]): TriggerAction {
  switch (d) {
    case "wake": return { do: d, note: "" };
    case "inbox": return { do: d, body: "" };
    case "steer": return { do: d, task: "", text: "" };
    case "command": return { do: d, argv: [] };
  }
}
export function describeWhen(c: TriggerCondition): string {
  switch (c.source) {
    case "event": return `on ${str(c.kind)}${c.task ? ` for ${str(c.task)}` : ""}`;
    case "every": return `every ${duration(Number(c.secs))}`;
    case "at": return `at ${str(c.at)}`;
    case "command": return `when \`${((c.argv as string[]) ?? []).join(" ")}\` succeeds`;
  }
}
export function describeThen(a: TriggerAction): string {
  switch (a.do) {
    case "wake": return "wake the coordinator";
    case "inbox": return "leave a note";
    case "steer": return `steer ${str(a.task)}`;
    case "command": return `run \`${((a.argv as string[]) ?? []).join(" ")}\``;
  }
}
export function duration(s: number): string {
  if (s % 86400 === 0) return s === 86400 ? "day" : `${s / 86400} days`;
  if (s % 3600 === 0) return s === 3600 ? "hour" : `${s / 3600} hours`;
  if (s % 60 === 0) return s === 60 ? "minute" : `${s / 60} minutes`;
  return `${s} seconds`;
}

/** Per posture, per kind of event: whether the coordinator wakes, and how you hear. One posture is shown at a time. */
export function AwayPolicy({ pid, a, onSaved }: { pid: string; a: ProjectAutomation; onSaved: (away: ProjectAutomation["away"]) => void }) {
  const [routes, setRoutes] = useState<AwayRoute[]>(a.away.routes);
  const [minutes, setMinutes] = useState(String(Math.round(a.away.digest_secs / 60)));
  const [posture, setPosture] = useState<AwayPosture>(a.away.posture === "present" ? "away" : a.away.posture);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => { setRoutes(a.away.routes); setMinutes(String(Math.round(a.away.digest_secs / 60))); }, [a.away]);
  const cell = (p: AwayPosture, o: AwayOccasion) => routes.find((r) => r.posture === p && r.occasion === o);
  const setCell = (p: AwayPosture, o: AwayOccasion, change: Partial<AwayRoute>) =>
    setRoutes(routes.map((r) => (r.posture === p && r.occasion === o ? { ...r, ...change } : r)));
  const mins = Number(minutes);
  const validMins = Number.isInteger(mins) && mins >= 1;
  const dirty = mins * 60 !== a.away.digest_secs || JSON.stringify(routes) !== JSON.stringify(a.away.routes);
  const save = async () => {
    setBusy(true); setErr(null);
    try {
      // Every cell goes; the daemon keeps only the ones that differ from the default.
      const all = routes.map(({ overridden: _, ...r }) => r);
      onSaved(await api.putAwayPolicy(pid, { digest_secs: mins * 60, routes: all }));
    } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  return (
    <div className="flex flex-col gap-3" data-testid="automation-away">
      <div className="flex flex-wrap items-center gap-2.5 font-sans text-s text-dim">
        <Badge tone="action" testid="automation-posture">{cap(a.away.posture)}</Badge>
        <span>now. {a.away.waiting} waiting for the next digest, {a.away.held} held for your return.</span>
      </div>
      <div className="flex flex-wrap items-center gap-3">
        <span className="font-sans text-control text-fg">While you are</span>
        <SegmentedControl label="Posture to edit" value={posture} onChange={setPosture} testid="automation-posture-pick"
          segments={POSTURES.map((p) => ({ value: p, label: cap(p) }))} />
      </div>
      <div className="overflow-x-auto rounded-m border border-line">
        <table className="w-full border-collapse font-sans text-control">
          <thead>
            <tr className="text-left text-s text-dim">
              <th className="px-3 py-2 font-medium">When</th>
              <th className="px-3 py-2 font-medium">Wake the coordinator</th>
              <th className="px-3 py-2 font-medium">You hear</th>
            </tr>
          </thead>
          <tbody>{OCCASIONS.map(([o, label]) => {
            const c = cell(posture, o);
            return (
              <tr key={o} className="border-t border-line" data-testid={`automation-route-${o}`}>
                <td className="px-3 py-1.5 text-fg">{label}</td>
                <td className="px-3 py-1.5">{c && <Toggle checked={c.wake} label={`${label} ${posture}: wake the coordinator`}
                  onCheckedChange={(on) => setCell(posture, o, { wake: on })} />}</td>
                <td className="px-3 py-1.5">{c && (
                  <span className="flex items-center gap-2">
                    <Select aria-label={`${label} ${posture}: you hear`} value={c.user} className="min-w-44"
                      onValueChange={(v) => setCell(posture, o, { user: v as AwayReach })}>
                      {REACH.map(([r, words]) => <option key={r} value={r}>{words}</option>)}
                    </Select>
                    {c.overridden && <Badge>Changed</Badge>}
                  </span>
                )}</td>
              </tr>
            );
          })}</tbody>
        </table>
      </div>
      <div className="flex flex-wrap items-center gap-2.5 font-sans text-control text-fg">
        <span>Send the digest every</span>
        <TextInput aria-label="Digest minutes" mono inputMode="numeric" className="w-20" value={minutes} invalid={!validMins}
          onChange={(e) => setMinutes(e.target.value.trim())} />
        <span>minutes</span>
        <span className="flex-1" />
        <Button kind="primary" disabled={busy || !dirty || !validMins} onClick={() => void save()}>Save policy</Button>
      </div>
      {err && <FormError testid="automation-away-error">{err}</FormError>}
      <FieldHint>Away holds your decisions for your return; quiet keeps you present but only interrupts for what matters.
        A policy where a decision or failure reaches no one is refused.</FieldHint>
    </div>
  );
}
