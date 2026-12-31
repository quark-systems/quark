// J9: a Project's dispatch rules, or the default rules every Project follows until it has its
// own. Each rule says when it applies and lists its candidates in order; the default covers every
// other task. Saving commits dispatch.yaml to the Project repo (or writes the default rules), and
// the test pane shows what a Project's rules would do with a task description. Rules can be copied
// from another Project or the defaults, and a Project can be reset to the defaults.
//
// The Queue tab shows what waits for a worker now and what holds it back.
//
// Keys: r, t and q switch between rules, test and queue, ⌘/Ctrl+Enter saves (rules) or runs the test.
// Rules: j/k or ↑/↓ move, Enter or e edits, n adds a rule, J/K move the rule down or up,
// x twice deletes it, Esc leaves a field.
import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  Account, api, ApiError, DispatchDefaults, DispatchFloor, DispatchProfile, DispatchRules, DispatchRulesDraft, DispatchRuleSpec, DispatchSelect, DispatchTest,
  HarnessInfo, HarnessModelList, HarnessValidation, NotAvailable,
} from "../api";
import { poolsFor } from "../accounts";
import { allProfiles, cleanDraft, cleanProfile, isBudget, move, problems, profileKey, profileLabel, sameDraft, unpickableWarning } from "../dispatch";
import { href } from "../nav";
import { useStore } from "../store";
import { errText } from "../util";
import { Unavailable } from "../components/Unavailable";
import { DispatchQueue } from "../components/queue/DispatchQueue";
import { DECIDER } from "../components/WhyThisAgent";
import { useDraft } from "../drafts";
import {
  Badge, Button, CandidateChip, CandidateEditor, CandidateSet, Field, FieldError, FieldHint, Fit, FloorTag, Form, FormActions, FormError, Icon, IconButton, Kbd,
  ModelPicker, Popover, SecretField, SegmentedControl, Select, TextArea, TextInput,
} from "../ui";
import { HarnessLogo } from "../components/WorkerCard/HarnessLogo";
import { cx } from "../ui/cx";
import { HarnessDefaults } from "./HarnessDefaults";
import { WebSearchSection } from "./WebSearch";
import { probeWebSearchOffered, useWebSearchOffered } from "../webSearchOffer";
import { connectionId, onConnectionChange } from "../api/client";
import { useSyncExternalStore } from "react";
import { WaitingForQuark } from "../ui/QuarkLoader";
import { onCluster } from "../cloud";

/** Save, replace or remove the classifier key behind a `keychain:` credential. Shows only that a key is saved, never its value. */
function ClassifierKey({ service, provider, url }: { service: string | null; provider: string; url?: string }) {
  const [status, setStatus] = useState<{ saved: boolean; kept_in?: string | null } | null>(null);
  const [value, setValue] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (!service) return;
    api.classifierKey(service).then((s) => setStatus(s)).catch((e) => setErr(errText(e)));
  }, [service]);
  if (!service) return null;
  const save = () => {
    setBusy(true); setErr(null);
    api.saveClassifierKey(service, provider, url, value)
      .then((s) => { setStatus(s); setValue(""); })
      .catch((e) => setErr(errText(e)))
      .finally(() => setBusy(false));
  };
  const remove = () => {
    setBusy(true); setErr(null);
    api.removeClassifierKey(service)
      .then(() => setStatus({ saved: false }))
      .catch((e) => setErr(errText(e)))
      .finally(() => setBusy(false));
  };
  return (
    <div className="flex flex-wrap items-end gap-2" data-testid="classifier-key">
      <span className="font-sans text-s text-dim">
        {status?.saved ? `Classifier key saved${status.kept_in ? ` (${status.kept_in})` : ""}.` : "No classifier key saved."}
      </span>
      <div className="min-w-56 flex-1"><SecretField label="Classifier key" placeholder={status?.saved ? "Enter a new key to replace it" : "Classifier key"} value={value} onChange={setValue} testid="classifier-key" /></div>
      <Button kind="quiet" disabled={!value.trim() || busy} onClick={save} data-testid="classifier-key-save">{status?.saved ? "Replace key" : "Save key"}</Button>
      {status?.saved && <Button kind="quiet" disabled={busy} onClick={remove} data-testid="classifier-key-remove">Remove key</Button>}
      {err && <span className="font-sans text-s text-error">{err}</span>}
    </div>
  );
}

type Tab = "rules" | "test" | "harnesses" | "queue" | "websearch";
const VALID: HarnessValidation = { valid: true, errors: [], warnings: [] };
const CHECKS: Record<string, string> = {
  harness_installed: "Harness installed", model_accepted: "Model accepted", account_health: "Account health", quota_headroom: "Quota headroom",
};

/** What the editor loaded: a Project's rules, or the default rules. */
type Saved = (DispatchRules & { shipped?: undefined; projects?: undefined }) | (DispatchDefaults & { project_id?: undefined; source?: undefined; commit?: undefined; classifier?: undefined });

/** `project` absent edits the default rules (a page of its own); a Project's rules sit in its Settings.
 *  `tab` opens the app-wide page on that tab (e.g. "websearch" from `#/dispatch/websearch`). */
export function Dispatch({ project: pid, tab: initialTab }: { project?: string; tab?: string }) {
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

  const credential = typeof saved?.classifier?.credential === "string" ? saved.classifier.credential : null;
  const classifierKey = ClassifierKey({ service: credential?.startsWith("keychain:") ? credential.slice("keychain:".length) : null, provider: String(saved?.classifier?.provider ?? "system1"), url: typeof saved?.classifier?.url === "string" ? saved.classifier.url : undefined });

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

  const [tab, setTab] = useState<Tab>(initialTab === "websearch" ? "websearch" : "rules");
  const offered = useWebSearchOffered();
  const conn = useSyncExternalStore(onConnectionChange, connectionId, () => "local");
  const authEpoch = useStore((s) => s.authEpoch);
  // The Web search tab is offered only when the section is; asked once per opening.
  useEffect(() => { if (!pid) void probeWebSearchOffered(); }, [pid]);
  useEffect(() => { if (tab === "websearch" && offered === false) setTab("rules"); }, [tab, offered]);
  // The selected row: a rule's index, or the number of rules for the default.
  const [sel, setSel] = useState(0);
  const count = draft?.rules.length ?? 0;
  const at = Math.min(sel, count);
  const [armed, setArmed] = useState(false);
  useEffect(() => { setArmed(false); }, [at, tab]);

  const dirty = !!draft && !!saved && !sameDraft(draft, saved);
  const issues = useMemo(() => (draft ? problems(draft, !pid) : []), [draft, pid]);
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

  // One candidate's editor is open at a time, and each harness's models are read once.
  const [openCand, setOpenCand] = useState<string | null>(null);
  const [modelLists, setModelLists] = useState<Record<string, HarnessModelList | { error: string } | "loading">>({});
  const loadModels = (harness: string) => {
    if (!harness || modelLists[harness]) return;
    setModelLists((m) => ({ ...m, [harness]: "loading" }));
    api.harnessModels(harness)
      .then((l) => setModelLists((m) => ({ ...m, [harness]: l })))
      .catch((e) => setModelLists((m) => ({ ...m, [harness]: { error: e instanceof NotAvailable ? "" : errText(e) } })));
  };
  const cctx: CandidateCtx = { workers, accounts, checks, openCand, setOpenCand, modelLists, loadModels, used: draft ? allProfiles(draft) : [] };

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
      // An open dropdown or candidate editor keeps its own keys.
      if (t?.closest("[role=listbox], [role=dialog], [data-radix-popper-content-wrapper]")) return;
      if (t?.closest("input, textarea, select, [contenteditable], [role=combobox]")) {
        if (e.key === "Escape") { e.preventDefault(); t.blur(); }
        return;
      }
      if (e.key === "r") { e.preventDefault(); show("rules"); return; }
      if (e.key === "t" && pid) { e.preventDefault(); show("test"); return; }
      if (e.key === "h" && isDefaults) { e.preventDefault(); show("harnesses"); return; }
      if (e.key === "q") { e.preventDefault(); show("queue"); return; }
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
    return <div className="empty">{connected ? "This project does not exist on the daemon." : <WaitingForQuark cluster={onCluster()} />}</div>;
  }

  const provider = saved?.classifier?.provider;
  const noClassifier = !saved?.classifier || provider === "none";
  const rule = draft && at < count ? draft.rules[at] : undefined;
  const mine = (where: number | "default") => issues.filter((p) => p.at === where);
  const blocked = issues.length > 0 || refused;
  const tabs = pid
    ? [{ value: "rules" as Tab, label: draft ? `Rules ${count}` : "Rules" }, { value: "test" as Tab, label: "Test" }, { value: "queue" as Tab, label: "Queue" }]
    : [{ value: "rules" as Tab, label: draft ? `Rules ${count}` : "Rules" }, { value: "harnesses" as Tab, label: "Harness defaults" },
        ...(offered === true ? [{ value: "websearch" as Tab, label: "Web search" }] : []), { value: "queue" as Tab, label: "Queue" }];

  const toolbar = (
    <div className="flex flex-wrap items-center gap-2.5" data-testid="dispatch-toolbar">
      <SegmentedControl label="Dispatch" value={tab} onChange={show} segments={tabs} testid="dispatch-tab" />
      <span className="flex-1" />
      {(tab === "rules" || tab === "test") && <>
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

  const body = tab === "queue" ? <DispatchQueue project={pid} /> : tab === "websearch" ? <WebSearchSection key={`${conn}#${authEpoch}`} onHide={() => setTab("rules")} /> : tab === "harnesses" ? <HarnessDefaults harnesses={harnesses} />
    : unavailable ? <Unavailable what={isDefaults ? "Dispatch" : "The dispatch rule editor"} endpoint={pid ? `GET /v1/projects/${pid}/dispatch` : "GET /v1/dispatch/defaults"} />
    : !draft ? (
      <div className="flex flex-col items-start gap-2 py-6 font-sans text-control text-dim">
        {loadErr ? <><FormError>{loadErr}</FormError><Button onClick={() => void load()}>Try again</Button></>
          : connected ? "Loading…" : <WaitingForQuark cluster={onCluster()} />}
      </div>
    ) : tab === "rules" ? (
      <div className="flex min-w-0 flex-col gap-3" data-testid="dispatch-list">
        <div className="flex flex-wrap items-start justify-between gap-x-6 gap-y-2">
          <Origin saved={saved!} copied={dirty ? copied : null} armed={resetArmed} busy={busy} onReset={() => void resetRules()} />
          <span className="font-sans text-s text-dim" data-testid="dispatch-classifier">
            {noClassifier ? "No classifier is configured, so the coordinator picks the rule for each task."
              : <>Classifier <span className="mono">{String(provider ?? "configured")}</span> matches each task to a rule.</>}
            {" "}Rules are tried top to bottom; Default catches the rest.
          </span>
        </div>
        {classifierKey}
        <div className="flex min-w-0 flex-col overflow-hidden rounded-l border border-line bg-surface-1">
          {draft.rules.map((r, i) => (
            <RuleRow key={i} on={i === at} onSelect={() => setSel(i)} n={i + 1} name={r.name?.trim() || ""} when={r.when.trim()}
              fix={mine(i).length > 0} select={r.select ?? null} defaultSelect={draft.default_select ?? null}
              onSelectMode={(select) => setRule(i, { ...r, select })} detailRef={i === at ? detail : undefined}
              candidates={<CandidateList at={i} ruleName={r.name?.trim() || `Rule ${i + 1}`} list={r.candidates}
                mode={(r.select ?? draft.default_select) === "quota-balanced" ? "pool" : "ordered"} ctx={cctx}
                onChange={(candidates) => setRule(i, { ...r, candidates })} />}>
              <div className="grid gap-3 min-[720px]:grid-cols-[minmax(160px,240px)_minmax(0,1fr)]">
                <Field label="Name">
                  <TextInput value={r.name ?? ""} aria-label="Rule name" placeholder="trivial-edit" mono
                    onChange={(e) => setRule(i, { ...r, name: e.target.value })} />
                </Field>
                <Field label="When" hint="The kind of task this rule is for, in plain words. The classifier reads it.">
                  <TextArea rows={2} value={r.when} aria-label="When" placeholder="Small edits to one file: a typo, a rename, a config value."
                    onChange={(e) => setRule(i, { ...r, when: e.target.value })} />
                </Field>
              </div>
              {kept(r).length > 0 && <FieldHint>Also set in dispatch.yaml and kept as written: {kept(r).join(", ")}.</FieldHint>}
              {mine(i).map((p) => <FieldError key={p.message}>{p.message}</FieldError>)}
              <div className="flex flex-wrap items-center gap-2">
                <Button kind="quiet" disabled={i === 0} onClick={() => moveRule(i, -1)}><Icon name="arrow-up" /> Move up</Button>
                <Button kind="quiet" disabled={i === count - 1} onClick={() => moveRule(i, 1)}><Icon name="arrow-down" /> Move down</Button>
                <span className="flex-1" />
                <Button kind={armed ? "danger" : "quiet"} data-testid="dispatch-delete"
                  onClick={() => (armed ? removeRule(i) : setArmed(true))}>
                  {armed ? "Delete? Press x again" : "Delete rule"}
                </Button>
              </div>
            </RuleRow>
          ))}
          <RuleRow on={at === count} onSelect={() => setSel(count)} name="Default" when="Every task no rule matches." isDefault
            fix={mine("default").length > 0} select={draft.default_select ?? null} defaultSelect={null}
            onSelectMode={(default_select) => edit((d) => ({ ...d, default_select }))} detailRef={at === count ? detail : undefined}
            candidates={<CandidateList at="default" ruleName="Default" list={draft.default}
              mode={draft.default_select === "quota-balanced" ? "pool" : "ordered"} ctx={cctx}
              onChange={(list) => edit((d) => ({ ...d, default: list }))} />}>
            <FieldHint>A task no rule matches gets one of these. A rule that doesn't say how it picks follows this one.</FieldHint>
            {mine("default").map((p) => <FieldError key={p.message}>{p.message}</FieldError>)}
          </RuleRow>
        </div>
        {err && (
          <FormError testid="dispatch-error">
            {err}{stale && <> <Button kind="quiet" onClick={() => void load()}>Load the rules on main</Button></>}
          </FormError>
        )}
        <div className="flex flex-wrap items-center gap-3">
          <Button onClick={addRule} data-testid="dispatch-add-rule"><Icon name="plus" /> Add rule</Button>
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
    <div className="screen scroll">
      <div className="mx-auto flex max-w-[1100px] flex-col gap-4 px-6 pt-5 pb-16" data-testid="dispatch-editor">
        <div className="flex flex-col gap-1">
          <h1 className="m-0 font-sans text-[20px] font-semibold text-fg">Dispatch</h1>
          <p className="m-0 font-sans text-s text-dim">The rules every project follows until it has its own, each harness's default model and effort, and what waits for a worker now.</p>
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

/** One rule (or the default) as a row: name, When and how it picks on the left, its candidates
 *  beside them. The selected row opens under itself to edit the name and When. */
function RuleRow({ on, onSelect, n, name, when, fix, select, defaultSelect, onSelectMode, candidates, isDefault, detailRef, children }: {
  on: boolean; onSelect: () => void; n?: number; name: string; when: string; fix: boolean;
  select: DispatchSelect | null; defaultSelect: DispatchSelect | null; onSelectMode: (s: DispatchSelect | null) => void;
  candidates: React.ReactNode; isDefault?: boolean; detailRef?: React.Ref<HTMLDivElement>; children: React.ReactNode;
}) {
  const effective: DispatchSelect = select ?? defaultSelect ?? "ordered";
  const title = name || "Unnamed rule";
  return (
    <div data-testid="dispatch-row" aria-current={on ? "true" : undefined} role="group" aria-label={isDefault ? "Default" : title}
      className={cx("flex flex-col gap-3 border-b border-line px-3 py-3 last:border-b-0", on && "bg-selection-subtle", isDefault && "bg-surface-2")}>
      <div className="flex flex-wrap items-start gap-x-4 gap-y-2">
        <div className="flex min-w-0 shrink-0 grow-0 basis-[240px] flex-col gap-1.5">
          <button type="button" onClick={onSelect} aria-expanded={on} data-testid="dispatch-row-select"
            className="flex min-w-0 cursor-pointer flex-col gap-0.5 rounded-s border-0 bg-transparent p-0 text-left font-sans focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent">
            <span className="flex min-w-0 items-center gap-2 text-control font-semibold text-fg">
              {n !== undefined && <span className="font-mono text-xs font-normal text-dim">{n}</span>}
              <Fit className={cx(!name && !isDefault && "font-normal text-dim")}>{title}</Fit>
              {fix && <Badge tone="action">Fix</Badge>}
            </span>
            <Fit lines={2} className="text-s text-dim">{when || "No condition yet"}</Fit>
          </button>
          <div className="flex flex-wrap items-center gap-2">
            <SegmentedControl size="sm" label={`How ${isDefault ? "the default" : title} picks a candidate`} value={effective}
              testid={isDefault ? "dispatch-default-select" : "dispatch-select"}
              onChange={(v) => onSelectMode(v as DispatchSelect)}
              segments={[{ value: "ordered", label: "In order" }, { value: "quota-balanced", label: "By quota" }]} />
            {!isDefault && (select === null
              ? <span className="font-sans text-xs text-dim">as Default</span>
              : <button type="button" onClick={() => onSelectMode(null)} className="cursor-pointer border-0 bg-transparent p-0 font-sans text-xs text-link hover:underline">Follow Default</button>)}
          </div>
        </div>
        <div className="flex min-w-[260px] flex-1 flex-col">{candidates}</div>
      </div>
      {on && <div ref={detailRef} data-testid="dispatch-detail" className="flex flex-col gap-3 border-t border-line pt-3">{children}</div>}
    </div>
  );
}

/** What every candidate list needs from the editor. */
interface CandidateCtx {
  workers: HarnessInfo[]; accounts: Account[]; checks: Record<string, HarnessValidation>;
  openCand: string | null; setOpenCand: (k: string | null) => void;
  modelLists: Record<string, HarnessModelList | { error: string } | "loading">; loadModels: (harness: string) => void;
  /** Every candidate in the rules, for models already in use. */
  used: DispatchProfile[];
}

const FLOOR_SCOPES: [string, string][] = [["all_models", "All models"], ["all_products", "All products"]];

/** Quota left for a candidate: the fullest enabled account that would run it (its pool, else the default account). */
function quotaLeft(c: DispatchProfile, accounts: Account[]): number | null {
  const fit = accounts.filter((a) => a.harness === c.harness && a.enabled !== false && (c.pool ? a.pools.includes(c.pool) : a.default));
  const known = fit.map((a) => a.quota.remaining_percent).filter(isNum);
  return known.length ? Math.max(...known) : null;
}
const isNum = (p: number | null | undefined): p is number => typeof p === "number";

/** A rule's candidates as chips, each opening its editor. */
function CandidateList({ at, ruleName, list, mode, ctx, onChange }: {
  at: number | "default"; ruleName: string; list: DispatchProfile[]; mode: "ordered" | "pool"; ctx: CandidateCtx;
  onChange: (list: DispatchProfile[]) => void;
}) {
  const { workers, accounts, checks, openCand, setOpenCand, modelLists, loadModels, used } = ctx;
  const key = (i: number) => `${at}:${i}`;
  const set = (i: number, p: DispatchProfile) => onChange(list.map((x, j) => (j === i ? p : x)));
  // Harnesses with an enabled account, and the one the candidate already names.
  const usable = (id: string) => accounts.length === 0 || accounts.some((a) => a.harness === id && a.enabled !== false);
  const tiles = (keep: string) => workers.filter((h) => h.id === keep || usable(h.id)).map((h) => ({ id: h.id, name: h.name, mark: <HarnessLogo harness={h.id} size={18} />, note: h.install.installed ? undefined : "not installed" }));
  const add = () => {
    const h = (workers.find((x) => x.install.installed && usable(x.id)) ?? workers.find((x) => x.install.installed) ?? workers[0])?.id ?? "";
    onChange([...list, { harness: h }]);
    setOpenCand(key(list.length));
    loadModels(h);
  };
  const chips = list.map((c, i) => {
    const h = workers.find((x) => x.id === c.harness);
    const check = checks[profileKey(c)];
    const n = `Candidate ${i + 1}`;
    const auto = h?.models.selection === "automatic";
    const name = h?.name ?? (c.harness || "No harness");
    const text = auto || !c.model ? name : c.model;
    const problem = check?.errors[0]?.message ?? (!c.harness ? "Pick a harness." : unpickableWarning(c));
    const words = [name, c.model && !auto ? c.model : null, c.effort ? `${c.effort} effort` : null, c.pool ? `pool ${c.pool}` : null,
      c.floor ? `skipped below ${c.floor.min_percent}% quota left` : null, h && !h.install.installed ? "not installed" : null, problem].filter(Boolean).join(" · ");
    const listed = modelLists[c.harness];
    const fromHarness = listed && listed !== "loading" && "models" in listed ? listed.models : [];
    const inUse = [...new Set(used.filter((u) => u.harness === c.harness && u.model).map((u) => u.model!))];
    const choices = [
      ...fromHarness.map((m) => ({ id: m.id, note: [m.default ? "default" : "", m.accounts?.length ? m.accounts.join(", ") : ""].filter(Boolean).join(" · ") || undefined })),
      ...inUse.filter((m) => !fromHarness.some((x) => x.id === m)).map((id) => ({ id, note: "in your rules" })),
    ];
    const open = openCand === key(i);
    return (
      <Popover key={i} label={`${n} in ${ruleName}`} open={open} testid="dispatch-candidate-editor"
        // Moving a candidate opens its editor at the new place; focus stays there.
        onCloseAutoFocus={(e) => { if (openCand !== null) e.preventDefault(); }}
        onOpenChange={(o) => { setOpenCand(o ? key(i) : null); if (o) loadModels(c.harness); }}
        trigger={
          <CandidateChip testid="dispatch-candidate" aria-label={`${n}: ${words}`} title={words} open={open}
            mark={<HarnessLogo harness={c.harness} size={16} />} text={text} mono={!(auto || !c.model)} effort={c.effort}
            tags={[...(c.pool ? [<span key="p">pool {c.pool}</span>] : []), ...(c.floor ? [<FloorTag key="f" percent={c.floor.min_percent} />] : []), ...(isBudget(c) ? [<span key="nq">no quota to check</span>] : [])]}
            quotaLeft={mode === "pool" ? quotaLeft(c, accounts) : null} problem={problem} />
        }>
        <CandidateEditor label={n} title={`${n} in ${ruleName}`} harnesses={tiles(c.harness)} harness={c.harness}
          // Another harness takes other models and efforts, and has its own pools.
          onHarness={(v) => { set(i, { harness: v }); loadModels(v); }}
          model={auto ? <span className="font-sans text-control text-dim">{name} picks its own model.</span> : (
            <ModelPicker value={c.model ?? ""} label={`${n} model`} choices={choices}
              placeholder={h?.models.selection === "provider_qualified" ? "Harness default (provider/model)" : "Harness default"}
              loading={listed === "loading"} error={listed && listed !== "loading" && "error" in listed && listed.error ? listed.error : null}
              onChange={(model) => set(i, { ...c, model: model || null })} />
          )}
          efforts={h?.efforts ?? []} effort={c.effort ?? null} onEffort={(effort) => set(i, { ...c, effort })}
          pools={poolsFor(accounts, c.harness)} pool={c.pool ?? null} onPool={(pool) => set(i, { ...c, pool })}
          floor={c.floor ?? null} scopes={FLOOR_SCOPES} onFloor={(floor) => set(i, { ...c, floor })}
          noQuota={isBudget(c)} onNoQuota={(on) => set(i, { ...c, pricing: on ? "budget" : null })}
          warning={unpickableWarning(c)}
          issues={<>
            {check?.errors.map((x) => <div key={x.field + x.code} data-testid="dispatch-issue"><FieldError>{x.message}</FieldError></div>)}
            {check?.warnings.map((x) => <FieldHint key={x.field + x.code}>{x.message}</FieldHint>)}
            {h && !h.install.installed && <FieldHint>{h.name} is not installed: <span className="mono">{h.install.install_hint}</span></FieldHint>}
          </>}
          onMove={mode === "ordered" ? {
            earlier: i > 0 ? () => { onChange(move(list, i, -1)); setOpenCand(key(i - 1)); } : undefined,
            later: i < list.length - 1 ? () => { onChange(move(list, i, 1)); setOpenCand(key(i + 1)); } : undefined,
          } : undefined}
          onRemove={() => { onChange(list.filter((_, j) => j !== i)); setOpenCand(null); }} />
      </Popover>
    );
  });
  return (
    <CandidateSet mode={mode} items={chips} label={`${ruleName} candidates`} testid="dispatch-candidates"
      add={<IconButton label={`Add candidate to ${ruleName}`} data-testid="dispatch-add-candidate" onClick={add}
        className="border border-dashed border-line-2"><Icon name="plus" /></IconButton>} />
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
          ? <>{saved.shipped ? "Quark's recommended tiers. Save to make them your own. " : "Your app-wide rules. "}
              Each new project starts with a copy. A rule with no candidates gets one for each agent you have set up when the project is created, picked for its tier.
              {n > 0 && (n === 1 ? " 1 older project follows them." : ` ${n} older projects follow them.`)}</>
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

/** The engine's own fields a rule sets, which the editor keeps and does not edit. */
function kept(r: DispatchRuleSpec): string[] {
  return [r.why ? "why" : "", r.approval ? "approval" : "", r.floor ? `floor (${floorWords(r.floor)})` : ""].filter(Boolean);
}

function floorWords(f: DispatchFloor) {
  return `${f.provider ? f.provider + " " : ""}${f.scope} below ${f.min_percent}%`;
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
