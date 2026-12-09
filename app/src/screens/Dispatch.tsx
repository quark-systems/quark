// J9: a Project's dispatch rules, or the default rules every Project follows until it has its
// own. Each rule says when it applies and lists its candidates in order; the default covers every
// other task. Saving commits dispatch.yaml to the Project repo (or writes the default rules), and
// the test pane shows what a Project's rules would do with a task description. Rules can be copied
// from another Project or the defaults, and a Project can be reset to the defaults.
//
// Keys: r and t switch between rules and test, ⌘/Ctrl+Enter saves (rules) or runs the test.
// Rules: j/k or ↑/↓ move, Enter or e edits, n adds a rule, J/K move the rule down or up,
// x twice deletes it, Esc leaves a field.
import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  Account, api, ApiError, DispatchDefaults, DispatchFloor, DispatchProfile, DispatchRules, DispatchRulesDraft, DispatchRuleSpec, DispatchSelect, DispatchTest,
  HarnessInfo, HarnessValidation, NotAvailable,
} from "../api";
import { poolsFor } from "../accounts";
import { allProfiles, cleanDraft, cleanProfile, move, problems, profileKey, profileLabel, sameDraft } from "../dispatch";
import { href } from "../nav";
import { useStore } from "../store";
import { errText } from "../util";
import { Unavailable } from "../components/Unavailable";
import { DECIDER } from "../components/WhyThisAgent";
import { useDraft } from "../drafts";
import {
  Badge, Button, Field, FieldError, FieldHint, Form, FormActions, FormError, Icon, IconButton, Kbd, SegmentedControl, Select, TextArea, TextInput,
} from "../ui";
import { cx } from "../ui/cx";
import { HarnessDefaults } from "./HarnessDefaults";

type Tab = "rules" | "test" | "harnesses";
const VALID: HarnessValidation = { valid: true, errors: [], warnings: [] };
const CHECKS: Record<string, string> = {
  harness_installed: "Harness installed", model_accepted: "Model accepted", account_health: "Account health", quota_headroom: "Quota headroom",
};

/** What the editor loaded: a Project's rules, or the default rules. */
type Saved = (DispatchRules & { shipped?: undefined; projects?: undefined }) | (DispatchDefaults & { project_id?: undefined; source?: undefined; commit?: undefined; classifier?: undefined });

/** `project` absent edits the default rules (a page of its own); a Project's rules sit in its Settings. */
export function Dispatch({ project: pid }: { project?: string }) {
  const project = useStore((s) => (pid ? s.projects[pid] : undefined));
  const projects = useStore((s) => s.projects);
  const connected = useStore((s) => s.connected);
  const isDefaults = !pid;

  const [saved, setSaved] = useState<Saved | null>(null);
  const [draft, setDraft] = useState<DispatchRulesDraft | null>(null);
  const [unavailable, setUnavailable] = useState(false);
  const [loadErr, setLoadErr] = useState<string | null>(null);
  const loaded = (r: Saved) => { setSaved(r); setDraft(cleanDraft(r)); setErr(null); setStale(false); setCopied(null); };
  const load = () => {
    setLoadErr(null);
    return (pid ? api.dispatchRules(pid) : api.dispatchDefaults()).then(loaded)
      .catch((e) => { if (e instanceof NotAvailable) setUnavailable(true); else setLoadErr(errText(e)); });
  };
  // Loaded once; a reconnect tries again only while there is nothing to edit, so it never replaces an edit in progress.
  useEffect(() => { if (!saved) void load(); }, [pid, connected]);

  const [harnesses, setHarnesses] = useState<HarnessInfo[]>([]);
  const [accounts, setAccounts] = useState<Account[]>([]);
  useEffect(() => {
    api.harnesses().then(setHarnesses).catch(() => setHarnesses([]));
    api.accounts().then(setAccounts).catch(() => setAccounts([]));
  }, []);
  // A candidate runs a worker.
  const workers = useMemo(() => harnesses.filter((h) => h.roles.includes("worker")), [harnesses]);

  // Each distinct candidate is checked once with the harness; an older daemon without the check passes it.
  const asked = useRef(new Map<string, Promise<HarnessValidation>>());
  const [checks, setChecks] = useState<Record<string, HarnessValidation>>({});
  const validate = (p: DispatchProfile): Promise<HarnessValidation> => {
    const key = profileKey(p);
    let pending = asked.current.get(key);
    if (!pending) {
      const { harness, model, effort, pool } = cleanProfile(p);
      pending = api.validateAgent({ harness, model, effort, pool }, "worker")
        .catch((e) => { if (e instanceof NotAvailable) return VALID; asked.current.delete(key); throw e; });
      asked.current.set(key, pending);
      pending.then((v) => setChecks((c) => ({ ...c, [key]: v }))).catch(() => undefined);
    }
    return pending;
  };
  useEffect(() => {
    if (!draft) return;
    const t = setTimeout(() => { for (const p of allProfiles(draft)) if (p.harness.trim()) void validate(p).catch(() => undefined); }, 250);
    return () => clearTimeout(t);
  }, [draft]);

  const [tab, setTab] = useState<Tab>("rules");
  // The selected row: a rule's index, or the number of rules for the default.
  const [sel, setSel] = useState(0);
  const count = draft?.rules.length ?? 0;
  const at = Math.min(sel, count);
  const [armed, setArmed] = useState(false);
  useEffect(() => { setArmed(false); }, [at, tab]);

  const dirty = !!draft && !!saved && !sameDraft(draft, saved);
  const issues = useMemo(() => (draft ? problems(draft) : []), [draft]);
  const refused = !!draft && allProfiles(draft).some((p) => checks[profileKey(p)]?.valid === false);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  // Set when main moved on from the revision the edit started at.
  const [stale, setStale] = useState(false);
  const [commit, setCommit] = useState<string | null>(null);

  const edit = (f: (d: DispatchRulesDraft) => DispatchRulesDraft) => { setDraft((d) => (d ? f(d) : d)); setCommit(null); };
  const setRule = (i: number, r: DispatchRuleSpec) => edit((d) => ({ ...d, rules: d.rules.map((x, j) => (j === i ? r : x)) }));
  const addRule = () => {
    edit((d) => ({ ...d, rules: [...d.rules, { name: "", when: "", select: null, candidates: [{ ...(d.default[0] ?? { harness: workers[0]?.id ?? "" }) }] }] }));
    setTab("rules"); setSel(count); focusFirst.current = true;
  };
  const removeRule = (i: number) => { edit((d) => ({ ...d, rules: d.rules.filter((_, j) => j !== i) })); setArmed(false); };
  const moveRule = (i: number, delta: number) => {
    if (i + delta < 0 || i + delta >= count) return;
    edit((d) => ({ ...d, rules: move(d.rules, i, delta) }));
    setSel(i + delta);
  };

  const save = async () => {
    if (!draft || !saved || busy || !dirty || issues.length) return;
    setBusy(true); setErr(null); setStale(false);
    const next = cleanDraft(draft);
    try {
      const answers = await Promise.all(allProfiles(next).map(validate));
      if (answers.some((v) => !v.valid)) { setErr("A harness refuses one of the candidates. Fix it, then save."); return; }
      const now: Saved = pid ? await api.saveDispatchRules(pid, next, saved.revision ?? null) : await api.saveDispatchDefaults(next, saved.revision);
      loaded(now); setCommit(now.commit ?? null);
    } catch (e) {
      setErr(errText(e));
      if (e instanceof ApiError && e.code === "dispatch_changed") setStale(true);
    } finally {
      setBusy(false);
    }
  };

  // Rules copied into the editor from another Project or the defaults, until saved or reverted.
  const [copied, setCopied] = useState<string | null>(null);
  const others = useMemo(() => Object.values(projects).filter((p) => p.id !== pid && !p.archived_at)
    .sort((a, b) => a.name.localeCompare(b.name)), [projects, pid]);
  const copyFrom = async (from: string) => {
    if (!from || !draft || busy) return;
    setErr(null);
    try {
      const r: DispatchRulesDraft = from === DEFAULTS ? await api.dispatchDefaults() : await api.dispatchRules(from);
      edit(() => cleanDraft(r));
      setSel(0);
      setCopied(from === DEFAULTS ? "Dispatch" : projects[from]?.name ?? from);
    } catch (e) {
      setErr(errText(e));
    }
  };

  // Reset to defaults (a Project) or restore the shipped defaults; pressed twice.
  const [resetArmed, setResetArmed] = useState(false);
  const resetRules = async () => {
    if (busy || !saved) return;
    if (!resetArmed) { setResetArmed(true); return; }
    setBusy(true); setErr(null); setResetArmed(false);
    try {
      const now: Saved = pid ? await api.resetDispatchRules(pid) : await api.forgetDispatchDefaults();
      loaded(now); setCommit(now.commit ?? null);
    } catch (e) {
      setErr(errText(e));
    } finally {
      setBusy(false);
    }
  };

  const [description, setDescription] = useDraft(`dispatch-test:${pid ?? "defaults"}`);
  const [testing, setTesting] = useState(false);
  const [test, setTest] = useState<{ result: DispatchTest; draft: boolean } | null>(null);
  const [testErr, setTestErr] = useState<string | null>(null);
  const runTest = async () => {
    if (!pid || !draft || testing || !description.trim() || (dirty && issues.length > 0)) return;
    setTesting(true); setTestErr(null);
    try {
      // Edited rules are tested as they stand, without saving them.
      const result = await api.testDispatch(pid, description.trim(), dirty ? cleanDraft(draft) : undefined);
      setTest({ result, draft: dirty });
    } catch (e) {
      setTest(null);
      setTestErr(e instanceof NotAvailable ? "Testing dispatch rules is not available from this daemon yet." : errText(e));
    } finally {
      setTesting(false);
    }
  };

  const detail = useRef<HTMLDivElement>(null);
  const describe = useRef<HTMLTextAreaElement>(null);
  const focusFirst = useRef(false);
  const focusDetail = () => detail.current?.querySelector<HTMLElement>("input, textarea, select")?.focus();
  useEffect(() => { if (focusFirst.current) { focusFirst.current = false; focusDetail(); } });
  const show = (t: Tab) => { setTab(t); if (t === "test") setTimeout(() => describe.current?.focus()); };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.altKey || e.defaultPrevented) return;
      const t = e.target as HTMLElement | null;
      if (t?.closest("[cmdk-root]")) return;
      if (e.metaKey || e.ctrlKey) {
        if (e.key === "Enter") { e.preventDefault(); if (tab === "test") void runTest(); else if (tab === "rules") void save(); }
        return;
      }
      // An open dropdown keeps its own keys.
      if (t?.closest("[role=listbox]")) return;
      if (t?.closest("input, textarea, select, [contenteditable], [role=combobox]")) {
        if (e.key === "Escape") { e.preventDefault(); t.blur(); }
        return;
      }
      if (e.key === "r") { e.preventDefault(); show("rules"); return; }
      if (e.key === "t" && pid) { e.preventDefault(); show("test"); return; }
      if (e.key === "h" && isDefaults) { e.preventDefault(); show("harnesses"); return; }
      if (tab !== "rules" || !draft) return;
      const to = (i: number) => { e.preventDefault(); setSel(Math.max(0, Math.min(count, i))); };
      switch (e.key) {
        case "j": case "ArrowDown": return to(at + 1);
        case "k": case "ArrowUp": return to(at - 1);
        case "J": if (at < count) { e.preventDefault(); moveRule(at, 1); } return;
        case "K": if (at < count) { e.preventDefault(); moveRule(at, -1); } return;
        case "n": e.preventDefault(); addRule(); return;
        case "Enter": case "e": e.preventDefault(); focusDetail(); return;
        case "x": if (at < count) { e.preventDefault(); if (armed) removeRule(at); else setArmed(true); } return;
        case "Escape": setArmed(false); return;
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  if (pid && !project) {
    return <div className="empty">{connected ? "This project does not exist on the daemon." : "Waiting for the daemon…"}</div>;
  }

  const provider = saved?.classifier?.provider;
  const noClassifier = !saved?.classifier || provider === "none";
  const rule = draft && at < count ? draft.rules[at] : undefined;
  const mine = (where: number | "default") => issues.filter((p) => p.at === where);
  const blocked = issues.length > 0 || refused;
  const tabs = pid
    ? [{ value: "rules" as Tab, label: draft ? `Rules ${count}` : "Rules" }, { value: "test" as Tab, label: "Test" }]
    : [{ value: "rules" as Tab, label: draft ? `Rules ${count}` : "Rules" }, { value: "harnesses" as Tab, label: "Harness defaults" }];

  const toolbar = (
    <div className="flex flex-wrap items-center gap-2.5" data-testid="dispatch-toolbar">
      <SegmentedControl label="Dispatch" value={tab} onChange={show} segments={tabs} testid="dispatch-tab" />
      <span className="flex-1" />
      {tab !== "harnesses" && <>
        {commit && !dirty && <span className="font-sans text-s text-dim" data-testid="dispatch-commit">Saved as commit <span className="font-mono">{commit.slice(0, 10)}</span></span>}
        {dirty && <Badge tone="action" testid="dispatch-dirty">Unsaved changes</Badge>}
        {dirty && <Button kind="quiet" onClick={() => { setDraft(cleanDraft(saved!)); setErr(null); setCopied(null); }}>Revert</Button>}
        {draft && saved && (
          <Select value="" aria-label="Copy rules from" testid="dispatch-copy" disabled={busy} className="w-44" onValueChange={(v) => void copyFrom(v)}>
            <option value="" disabled>Copy from…</option>
            {!isDefaults && <option value={DEFAULTS}>Dispatch (app-wide)</option>}
            {others.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
          </Select>
        )}
        <Button kind="primary" disabled={!dirty || busy || blocked} onClick={() => void save()} data-testid="dispatch-save"
          title={blocked ? "Fix what is marked before saving" : isDefaults ? "Save the rules every project follows until it has its own" : "Commit dispatch.yaml to the Project repo"}>
          {busy ? "Saving…" : isDefaults ? "Save" : "Save and commit"}
        </Button>
      </>}
    </div>
  );

  const body = tab === "harnesses" ? <HarnessDefaults harnesses={harnesses} />
    : unavailable ? <Unavailable what={isDefaults ? "Dispatch" : "The dispatch rule editor"} endpoint={pid ? `GET /v1/projects/${pid}/dispatch` : "GET /v1/dispatch/defaults"} />
    : !draft ? (
      <div className="flex flex-col items-start gap-2 py-6 font-sans text-control text-dim">
        {loadErr ? <><FormError>{loadErr}</FormError><Button onClick={() => void load()}>Try again</Button></>
          : connected ? "Loading…" : "Waiting for the daemon…"}
      </div>
    ) : tab === "rules" ? (
      <div className="grid gap-4 min-[860px]:grid-cols-[minmax(220px,280px)_1fr]">
        <div className="flex min-w-0 flex-col gap-2" data-testid="dispatch-list">
          <Origin saved={saved!} copied={dirty ? copied : null} armed={resetArmed} busy={busy} onReset={() => void resetRules()} />
          <div className="flex flex-col overflow-hidden rounded-m border border-line">
            {draft.rules.map((r, i) => (
              <RuleRow key={i} on={i === at} onClick={() => setSel(i)} n={i + 1}
                title={r.name?.trim() || <span className="text-dim">unnamed rule</span>} sub={r.when.trim() || "no condition yet"}
                fix={mine(i).length > 0} candidates={r.candidates.length} />
            ))}
            <RuleRow on={at === count} onClick={() => setSel(count)} title="Default" sub="Every task no rule matches"
              fix={mine("default").length > 0} candidates={draft.default.length} />
          </div>
          <div><Button onClick={addRule} data-testid="dispatch-add-rule"><Icon name="plus" /> Add rule</Button></div>
          <FieldHint>
            <span data-testid="dispatch-classifier">
              {noClassifier ? "No classifier is configured, so the coordinator picks the rule for each task."
                : <>Classifier <span className="mono">{String(provider ?? "configured")}</span> matches each task to a rule.</>}
              {" "}Rules are tried in order.
            </span>
          </FieldHint>
        </div>
        <div className="flex min-w-0 flex-col gap-3">
          <div ref={detail} data-testid="dispatch-detail" className="flex flex-col gap-4 rounded-m border border-line bg-surface-2 p-4">
            {rule ? (
              <>
                <Field label="Name">
                  <TextInput value={rule.name ?? ""} aria-label="Rule name" placeholder="trivial-edit" mono
                    onChange={(e) => setRule(at, { ...rule, name: e.target.value })} />
                </Field>
                <Field label="When" hint="The kind of task this rule is for, in plain words.">
                  <TextArea rows={3} value={rule.when} aria-label="When" placeholder="Small edits to one file: a typo, a rename, a config value."
                    onChange={(e) => setRule(at, { ...rule, when: e.target.value })} />
                </Field>
                <Candidates label="Candidates" list={rule.candidates} workers={workers} accounts={accounts} checks={checks}
                  onChange={(candidates) => setRule(at, { ...rule, candidates })} />
                <PickBy label="How a candidate is picked" value={rule.select ?? null} unset={`As the default (${selectWords(draft.default_select)})`}
                  onChange={(select) => setRule(at, { ...rule, select })} testid="dispatch-select" />
                {kept(rule).length > 0 && <FieldHint>Also set in dispatch.yaml and kept as written: {kept(rule).join(", ")}.</FieldHint>}
                {mine(at).map((p) => <FieldError key={p.message}>{p.message}</FieldError>)}
                <div className="flex flex-wrap items-center gap-2 border-t border-line pt-3">
                  <Button kind="quiet" disabled={at === 0} onClick={() => moveRule(at, -1)}><Icon name="arrow-up" /> Move up</Button>
                  <Button kind="quiet" disabled={at === count - 1} onClick={() => moveRule(at, 1)}><Icon name="arrow-down" /> Move down</Button>
                  <span className="flex-1" />
                  <Button kind={armed ? "danger" : "quiet"} data-testid="dispatch-delete"
                    onClick={() => (armed ? removeRule(at) : setArmed(true))}>
                    {armed ? "Delete? Press x again" : "Delete rule"}
                  </Button>
                </div>
              </>
            ) : (
              <>
                <FieldHint>A task no rule matches gets one of these.</FieldHint>
                <Candidates label="Default candidates" list={draft.default} workers={workers} accounts={accounts} checks={checks}
                  onChange={(list) => edit((d) => ({ ...d, default: list }))} />
                <PickBy label="Default select" value={draft.default_select ?? null} unset="Not set (ordered)"
                  hint="How a list of candidates is resolved where a rule does not say."
                  onChange={(default_select) => edit((d) => ({ ...d, default_select }))} testid="dispatch-default-select" />
                {mine("default").map((p) => <FieldError key={p.message}>{p.message}</FieldError>)}
              </>
            )}
            {err && (
              <FormError testid="dispatch-error">
                {err}{stale && <> <Button kind="quiet" onClick={() => void load()}>Load the rules on main</Button></>}
              </FormError>
            )}
          </div>
          <Keys>
            <Kbd keys="j" /><Kbd keys="k" /> move · <Kbd keys="e" /> edit · <Kbd keys="n" /> new rule · <Kbd keys="J" /><Kbd keys="K" /> reorder ·{" "}
            <Kbd keys="x" /><Kbd keys="x" /> delete · <Kbd keys="⌘/Ctrl ↵" /> save · <Kbd keys="r" /><Kbd keys="t" /> rules/test
          </Keys>
        </div>
      </div>
    ) : (
      <div className="grid gap-4 min-[860px]:grid-cols-[minmax(260px,1fr)_minmax(0,1.4fr)]">
        <Form onSubmit={(e) => { e.preventDefault(); void runTest(); }} data-testid="dispatch-test-form">
          <Field label="Task description">
            <TextArea ref={describe} rows={8} value={description} aria-label="Task description" onChange={(e) => setDescription(e.target.value)}
              placeholder="The task as it would be briefed to a worker." />
          </Field>
          <FieldHint>
            <span data-testid="dispatch-test-scope">{dirty ? "Tests the rules as edited here. Nothing is saved or dispatched." : "Tests the saved rules. Nothing is dispatched."}</span>
          </FieldHint>
          {dirty && issues.length > 0 && <FieldError>Fix what is marked in the rules before testing them.</FieldError>}
          <FormActions>
            <Button kind="primary" type="submit" disabled={testing || !description.trim() || (dirty && issues.length > 0)}>
              {testing ? "Testing…" : "Run test"}
            </Button>
          </FormActions>
          <Keys><Kbd keys="⌘/Ctrl ↵" /> run the test · <Kbd keys="Esc" /> leave the box · <Kbd keys="r" /><Kbd keys="t" /> rules/test</Keys>
        </Form>
        <div className="min-w-0">
          {testErr ? <FormError testid="dispatch-test-error">{testErr}</FormError>
            : test ? <TestResult t={test.result} draft={test.draft} rules={draft} />
            : <p className="m-0 font-sans text-control text-dim">Describe a task to see the rule it matches and whether each candidate could run it now.</p>}
        </div>
      </div>
    );

  if (pid) return <div className="flex flex-col gap-4" data-testid="dispatch-editor">{toolbar}{body}</div>;
  return (
    <div className="screen min-h-0 flex-1 overflow-y-auto">
      <div className="mx-auto flex max-w-[1100px] flex-col gap-4 px-6 pt-5 pb-16" data-testid="dispatch-editor">
        <div className="flex flex-col gap-1">
          <h1 className="m-0 font-sans text-[20px] font-semibold text-fg">Dispatch</h1>
          <p className="m-0 font-sans text-s text-dim">The rules every project follows until it has its own, and each harness's default model and effort.</p>
        </div>
        {toolbar}
        {body}
      </div>
    </div>
  );
}

/** The Copy from… value for the default rules. */
const DEFAULTS = "\u0000defaults";

function Keys({ children }: { children: React.ReactNode }) {
  return <div className="flex flex-wrap items-center gap-1 font-sans text-xs text-dim">{children}</div>;
}

function RuleRow({ on, onClick, n, title, sub, fix, candidates }: {
  on: boolean; onClick: () => void; n?: number; title: React.ReactNode; sub: string; fix: boolean; candidates: number;
}) {
  return (
    <button type="button" onClick={onClick} data-testid="dispatch-row" aria-current={on ? "true" : undefined}
      className={cx(
        "flex cursor-pointer flex-col gap-0.5 border-0 border-b border-line bg-transparent px-3 py-2 text-left font-sans last:border-b-0",
        "focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-accent",
        on ? "bg-selection-strong" : "hover:bg-selection",
      )}>
      <span className="flex items-center gap-2 text-control text-fg">
        {n !== undefined && <span className="font-mono text-xs text-dim">{n}</span>}
        <span className="min-w-0 flex-1 truncate">{title}</span>
        {fix && <Badge tone="action">Fix</Badge>}
      </span>
      <span className="flex items-center gap-2 text-s text-dim">
        <span className="min-w-0 flex-1 truncate">{sub}</span>
        <span className="shrink-0 font-mono text-xs tabular-nums">{candidates} candidate{candidates === 1 ? "" : "s"}</span>
      </span>
    </button>
  );
}

/** How a list of candidates is resolved: the first that can run, or the one with the most quota. */
function PickBy({ label, value, unset, hint, onChange, testid }: {
  label: string; value: DispatchSelect | null; unset: string; hint?: string; onChange: (v: DispatchSelect | null) => void; testid?: string;
}) {
  return (
    <Field group label={label} hint={[hint, value === "quota-balanced" ? "The candidate with the most quota to spend." : value === "ordered" ? "The first candidate that can run." : undefined]}>
      <SegmentedControl label={label} value={value ?? "unset"} testid={testid}
        onChange={(v) => onChange(v === "unset" ? null : v as DispatchSelect)}
        segments={[{ value: "unset", label: unset }, { value: "ordered", label: "Ordered" }, { value: "quota-balanced", label: "Quota-balanced" }]} />
    </Field>
  );
}

/** Where the rules come from, and the way back to the defaults. */
function Origin({ saved, copied, armed, busy, onReset }: {
  saved: Saved; copied: string | null; armed: boolean; busy: boolean; onReset: () => void;
}) {
  const isDefaults = saved.project_id === undefined;
  const follows = !isDefaults && saved.source === "defaults";
  const resettable = isDefaults ? !saved.shipped : !follows;
  const n = saved.projects?.length ?? 0;
  return (
    <div className="flex flex-col items-start gap-2 font-sans text-s text-dim" data-testid="dispatch-origin">
      {copied && <Badge tone="action" testid="dispatch-copied">Copied from {copied}. Save to keep them.</Badge>}
      <div>
        {isDefaults
          ? <>{saved.shipped ? "Quark's recommended tiers, with candidates from the harnesses on this computer. Save to make them your own. " : "Your app-wide rules. "}
              Every project follows them until you save rules for it. {n === 1 ? "1 project follows them." : `${n} projects follow them.`}</>
          : follows
            ? <>This project follows the app-wide rules in <a className="text-link" href={href({ name: "defaults" })} data-testid="dispatch-defaults-link">Dispatch</a>. Saving changes here gives it rules of its own.</>
            : <>This project has its own rules. Reset to defaults to follow the app-wide rules in <a className="text-link" href={href({ name: "defaults" })} data-testid="dispatch-defaults-link">Dispatch</a> again.</>}
      </div>
      {resettable && (
        <Button kind={armed ? "danger" : "secondary"} disabled={busy} onClick={onReset} data-testid="dispatch-reset"
          title={isDefaults ? "Forget your app-wide rules and use Quark's recommended tiers" : "Drop this project's own rules; the change is committed and kept in its history"}>
          {armed ? "Press again to confirm" : isDefaults ? "Restore recommended tiers" : "Reset to defaults"}
        </Button>
      )}
    </div>
  );
}

function selectWords(s: DispatchSelect | null | undefined) { return s === "quota-balanced" ? "quota-balanced" : "ordered"; }

/** The engine's own fields a rule sets, which the editor keeps and does not edit. */
function kept(r: DispatchRuleSpec): string[] {
  return [r.why ? "why" : "", r.approval ? "approval" : "", r.floor ? `floor (${floorWords(r.floor)})` : ""].filter(Boolean);
}

function floorWords(f: DispatchFloor) {
  return `${f.provider ? f.provider + " " : ""}${f.scope} below ${f.min_percent}%`;
}

const FLOOR_SCOPES: [string, string][] = [["all_models", "all models"], ["all_products", "all products"]];

/** A candidate's quota floor: below `min_percent` left at `scope`, dispatch skips the candidate. */
function QuotaFloor({ label, floor, onChange }: {
  label: string; floor: DispatchFloor | null; onChange: (f: DispatchFloor | null) => void;
}) {
  if (!floor) {
    return (
      <div>
        <Button kind="quiet" aria-label={`Add ${label.toLowerCase()} quota floor`}
          onClick={() => onChange({ scope: "all_models", min_percent: 15 })}><Icon name="plus" /> Quota floor</Button>
      </div>
    );
  }
  const scopes = FLOOR_SCOPES.some(([v]) => v === floor.scope) ? FLOOR_SCOPES : [...FLOOR_SCOPES, [floor.scope, floor.scope] as [string, string]];
  return (
    <div className="flex flex-wrap items-center gap-2 font-sans text-control text-fg" data-testid="dispatch-floor">
      <span>Skip it when quota left for</span>
      <Select value={floor.scope} aria-label={`${label} floor scope`} className="w-36" onValueChange={(scope) => onChange({ ...floor, scope })}>
        {scopes.map(([v, words]) => <option key={v} value={v}>{words}</option>)}
      </Select>
      <span>is below</span>
      <TextInput mono inputMode="numeric" className="w-16" value={floor.min_percent} aria-label={`${label} floor percent`}
        onChange={(e) => onChange({ ...floor, min_percent: Math.min(100, Math.max(0, Number(e.target.value) || 0)) })} />
      <span>%</span>
      <IconButton label={`Remove ${label.toLowerCase()} quota floor`} onClick={() => onChange(null)}><Icon name="close" /></IconButton>
    </div>
  );
}

/** An ordered candidate list: harness, model, effort and account pool each, checked with the harness as it is edited. */
function Candidates({ label, list, workers, accounts, checks, onChange }: {
  label: string; list: DispatchProfile[]; workers: HarnessInfo[]; accounts: Account[];
  checks: Record<string, HarnessValidation>; onChange: (list: DispatchProfile[]) => void;
}) {
  const set = (i: number, p: DispatchProfile) => onChange(list.map((x, j) => (j === i ? p : x)));
  return (
    <Field group label={label} testid="dispatch-candidates" hint="Tried in order; the first that can run gets the task, unless the rule picks by quota.">
      {list.map((c, i) => {
        const h = workers.find((x) => x.id === c.harness);
        const pools = poolsFor(accounts, c.harness);
        const check = checks[profileKey(c)];
        const n = `Candidate ${i + 1}`;
        return (
          <div className="flex flex-col gap-2.5 rounded-m border border-line bg-surface-1 p-3" key={i} data-testid="dispatch-candidate">
            <div className="flex flex-wrap items-center gap-2">
              <span className="w-4 font-mono text-xs text-dim">{i + 1}</span>
              <Select value={c.harness} aria-label={`${n} harness`} className="w-40"
                // Another harness takes other models and efforts, and has its own pools.
                onValueChange={(v) => set(i, { harness: v })}>
                {!h && <option value={c.harness}>{c.harness || "Pick a harness"}</option>}
                {workers.map((x) => <option key={x.id} value={x.id}>{x.name}{x.install.installed ? "" : " (not installed)"}</option>)}
              </Select>
              {h?.models.selection === "automatic" ? <span className="font-sans text-s text-dim">picks its own model</span> : (
                <TextInput mono className="min-w-0 flex-[1_1_160px]" value={c.model ?? ""} aria-label={`${n} model`} onChange={(e) => set(i, { ...c, model: e.target.value })}
                  placeholder={h?.models.selection === "provider_qualified" ? "provider/model" : "Model (optional)"} />
              )}
              <Select value={c.effort ?? ""} aria-label={`${n} effort`} className="w-36" onValueChange={(v) => set(i, { ...c, effort: v || null })}>
                <option value="">Default effort</option>
                {[...new Set([...(h?.efforts ?? []), ...(c.effort ? [c.effort] : [])])].map((x) => <option key={x} value={x}>{x}</option>)}
              </Select>
              <Select value={c.pool ?? ""} aria-label={`${n} account pool`} className="w-40" onValueChange={(v) => set(i, { ...c, pool: v || null })}>
                <option value="">Default account</option>
                {[...new Set([...pools, ...(c.pool ? [c.pool] : [])])].map((p) => <option key={p} value={p}>Pool: {p}</option>)}
              </Select>
              <span className="ml-auto flex items-center">
                <IconButton label={`Move ${n.toLowerCase()} up`} disabled={i === 0} onClick={() => onChange(move(list, i, -1))}><Icon name="arrow-up" /></IconButton>
                <IconButton label={`Move ${n.toLowerCase()} down`} disabled={i === list.length - 1} onClick={() => onChange(move(list, i, 1))}><Icon name="arrow-down" /></IconButton>
                <IconButton label={`Remove ${n.toLowerCase()}`} onClick={() => onChange(list.filter((_, j) => j !== i))}><Icon name="close" /></IconButton>
              </span>
            </div>
            <QuotaFloor label={n} floor={c.floor ?? null} onChange={(floor) => set(i, { ...c, floor })} />
            {check?.errors.map((x) => <div key={x.field + x.code} data-testid="dispatch-issue"><FieldError>{x.message}</FieldError></div>)}
            {check?.warnings.map((x) => <FieldHint key={x.field + x.code}>{x.message}</FieldHint>)}
            {h && !h.install.installed && <FieldHint>{h.name} is not installed: <span className="mono">{h.install.install_hint}</span></FieldHint>}
          </div>
        );
      })}
      <div>
        <Button data-testid="dispatch-add-candidate"
          onClick={() => onChange([...list, { harness: (workers.find((x) => x.install.installed) ?? workers[0])?.id ?? "" }])}><Icon name="plus" /> Add candidate</Button>
      </div>
    </Field>
  );
}

const Mark = ({ ok }: { ok: boolean }) => (
  <span className={ok ? "text-green" : "text-red"} aria-label={ok ? "passed" : "failed"} role="img">{ok ? "✓" : "✗"}</span>
);

/** What the rules would do with the description: the matched rule, then every candidate with its checks. */
function TestResult({ t, draft, rules }: { t: DispatchTest; draft: boolean; rules: DispatchRulesDraft }) {
  // The resolution names a rule by position; the rules give it its name.
  const nameOf = (id: string) => (id === "default" ? "default" : rules.rules[Number(id.replace(/^rule_/, "")) - 1]?.name?.trim() || id);
  const passing = t.candidates.filter((c) => c.passed).length;
  return (
    <div className="flex flex-col gap-3 font-sans text-control" data-testid="dispatch-test-result">
      <p className="m-0 text-fg" data-testid="dispatch-test-summary">{t.summary}</p>
      <dl className="m-0 grid grid-cols-[max-content_1fr] items-center gap-x-4 gap-y-1.5">
        <dt className="text-dim">Rules</dt>
        <dd className="m-0">{draft ? <Badge tone="action">As edited, not saved</Badge> : <Badge>Saved</Badge>}</dd>
        <dt className="text-dim">Matched rule</dt>
        <dd className="m-0 flex flex-wrap items-center gap-2" data-testid="dispatch-test-rule">
          {t.rule ? <><Badge tone="action">{nameOf(t.rule.id)}</Badge>{t.rule.when && <span className="text-dim">{t.rule.when}</span>}</>
            : <span className="text-dim">none: the coordinator would pick</span>}
        </dd>
        <dt className="text-dim">Decided by</dt>
        <dd className="m-0"><Badge tone="action">{DECIDER[t.decided_by] ?? t.decided_by}</Badge></dd>
        {t.chosen && <><dt className="text-dim">Would select</dt><dd className="m-0 font-mono" data-testid="dispatch-test-chosen">{profileLabel(t.chosen)}</dd></>}
        <dt className="text-dim">Classifier</dt>
        <dd className="m-0">
          {t.classifier.provider === "none" ? <span className="text-dim">none</span> : (
            <>
              <span className="font-mono">{t.classifier.provider}</span>
              {t.classifier.model && <span className="font-mono"> · {t.classifier.model}</span>}
              {t.classifier.confidence != null && <> · {Math.round(t.classifier.confidence * 100)}% confidence</>}
            </>
          )}
        </dd>
      </dl>
      <div className="flex flex-col overflow-hidden rounded-m border border-line" data-testid="dispatch-test-candidates">
        <div className="flex items-baseline gap-2 border-b border-line bg-surface-2 px-3 py-2">
          <span className="font-semibold text-fg">Candidates</span>
          <span className="text-s text-dim">{passing} of {t.candidates.length} could start a worker now</span>
        </div>
        {t.candidates.map((c, i) => {
          const chosen = !!t.chosen && c.harness === t.chosen.harness && (c.model ?? null) === (t.chosen.model ?? null);
          return (
            <div key={i} className="flex flex-col gap-1.5 border-b border-line px-3 py-2 last:border-b-0" data-testid="dispatch-test-candidate">
              <div className="flex flex-wrap items-center gap-2">
                <Mark ok={c.passed} />
                <span className="font-mono">{profileLabel(c)}</span>
                {c.pool && <Badge>pool {c.pool}</Badge>}
                <Badge>{c.rule_name ?? nameOf(c.rule.id)}</Badge>
                {chosen && <Badge tone="action">Would be chosen</Badge>}
                <span className={c.passed ? "text-fg" : "text-red"} data-testid="dispatch-test-reason">{c.reason}</span>
              </div>
              <ul className="m-0 flex list-none flex-col gap-0.5 pl-5 text-s">
                {c.checks.map((k) => (
                  <li key={k.check} data-testid="dispatch-test-check">
                    <Mark ok={k.passed} />{" "}
                    <span className="text-dim">{CHECKS[k.check] ?? k.check}</span> <span>{k.detail}</span>
                  </li>
                ))}
              </ul>
            </div>
          );
        })}
        {!t.candidates.length && <p className="m-0 px-3 py-3 text-dim">The rules list no candidates.</p>}
      </div>
    </div>
  );
}
