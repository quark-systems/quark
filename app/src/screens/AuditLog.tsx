// Audit log: the Quark-wide record of important actions, for admins only.
// Entries carry sign-in ids and email addresses, so they stay in this
// component's memory only: never in the address, storage, logs or page
// context, and they are dropped when the page is left or the connection
// changes (the route remounts this component keyed by connection id).
// Filters live in state for the same reason. The dock's context for this
// route is empty (see shell/askContext.ts), so nothing from an entry,
// filter or detail goes into what a side chat sends. The page, drawer and
// dialogs carry ph-no-capture, so usage analytics never sees them.
import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, type AuditEntry, type AuditFilters, type AuditQuery } from "../api";
import { isAuditDisabled, isAuditForbidden, isAuditUnauthorized, isAuditUnavailable, type AuditPrune } from "../api/audit";
import { forgetAuditAccess } from "../auditAccess";
import { useStore } from "../store";
import { errText } from "../util";
import { Button, Dialog, Drawer, EmptyState, Facts, Fit, Select, StatePill, TextInput } from "../ui";
import { accountableSourceWords, actorWords, countWords, entryWhatWords, isValidRetention, listPersonDisplay, missingEntryNotes, personDisplay, prunedNote, proofLine, retentionCutoff, retentionShort, retentionWords, resultWords, targetWords, timeWords } from "../auditWords";

type LoadState = "loading" | "ok" | "forbidden" | "disabled" | "unavailable" | "failed";
type PersonFilter = { issuer: string; subject: string; label: string };
type TargetFilter = { kind: string; id: string; label: string };

const PAGE_SIZE = 50;
const RESULTS = ["", "done", "failed", "refused", "requested"];
const RESULT_LABELS: Record<string, string> = { "": "Any result", done: "Done", failed: "Failed", refused: "Refused", requested: "Requested" };
const ACTIONS = ["", "secret.", "credential.", "account_key.", "account_host_token.", "classifier_key.", "web_search.", "auth.", "agent.", "decision.", "approval.", "pr.", "owner.change", "project.delete", "audit_log.change_retention"];
const ACTION_LABELS: Record<string, string> = {
  "secret.": "Secret actions", "credential.": "Credential actions", "account_key.": "Account key actions",
  "account_host_token.": "Account host token actions", "classifier_key.": "Classifier key actions",
  "web_search.": "Web search actions",
  "auth.": "Sign-in actions", "agent.": "Agent actions", "decision.": "Decision actions",
  "approval.": "Approval actions", "pr.": "Pull request actions",
  "owner.change": "Changed the Project's owner", "project.delete": "Deleted a Project",
  "audit_log.change_retention": "Changed how long entries are kept",
};

function pillState(result: string): "done" | "failed" | "needs" | "queued" | null {
  return result === "done" ? "done" : result === "failed" ? "failed" : result === "refused" ? "needs" : result === "requested" ? "queued" : null;
}

function samePerson(a: AuditEntry["actor"], b: AuditEntry["accountable"]): boolean {
  return a.kind === "person" && !!a.issuer && !!a.subject && a.issuer === b.issuer && a.subject === b.subject;
}

/** A datetime-local value back to an RFC 3339 instant, or undefined when empty/invalid. */
function localToIso(text: string): string | undefined {
  if (!text) return undefined;
  const d = new Date(text);
  return isFinite(d.getTime()) ? d.toISOString() : undefined;
}

export function AuditLog() {
  const projects = useStore((s) => s.projects);
  const authExpired = useStore((s) => s.authExpired);
  const [state, setState] = useState<LoadState>("loading");
  const [error, setError] = useState("");
  const [entries, setEntries] = useState<AuditEntry[]>([]);
  const [hasMore, setHasMore] = useState(false);
  const [nextCursor, setNextCursor] = useState<number | null>(null);
  const [retention, setRetention] = useState<number | null | undefined>(undefined);
  // `null` (nothing was ever deleted by age) is not `undefined` (the
  // answer carried no `pruned` field): only the latter says nothing.
  const [pruned, setPruned] = useState<AuditPrune | null | undefined>(undefined);
  // Whether the answer the shown entries came from was filtered. The
  // list can lag the filter state by one render (filter cleared, entries
  // still the filtered ones), so the missing-line decision uses this
  // recorded flag as well as the current filters.
  const [entriesFiltered, setEntriesFiltered] = useState(false);
  // The order the shown entries came from, like entriesFiltered: during
  // a reload the select can already hold the new order while the old
  // entries are still on screen.
  const [loadedOrder, setLoadedOrder] = useState<"newest" | "oldest">("newest");
  const [filters, setFilters] = useState<AuditFilters>({});
  const [fromText, setFromText] = useState("");
  const [toText, setToText] = useState("");
  const [personFilter, setPersonFilter] = useState<PersonFilter | null>(null);
  const [targetFilter, setTargetFilter] = useState<TargetFilter | null>(null);
  const [order, setOrder] = useState<"newest" | "oldest">("newest");
  const [loadingMore, setLoadingMore] = useState(false);
  const [moreError, setMoreError] = useState("");
  const [selected, setSelected] = useState<AuditEntry | null>(null);
  const [retentionOpen, setRetentionOpen] = useState(false);
  const [editDays, setEditDays] = useState("365");
  const [editKeepAll, setEditKeepAll] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState("");
  const [confirmShorten, setConfirmShorten] = useState<number | null>(null);
  const seqRef = useRef(0);
  // Whether this page is still mounted: a save answered after the page is
  // gone (or after a connection switch) must not touch state or reload.
  const mountedRef = useRef(false);
  useEffect(() => {
    mountedRef.current = true;
    return () => { mountedRef.current = false; };
  }, []);

  const nameFor = useCallback((kind: string, id: string) => {
    if (kind === "project") return projects[id]?.name ?? null;
    return null;
  }, [projects]);

  // A 401 or 403 from any call drops everything on screen and forgets the
  // remembered access answer: the rows were this sign-in's (or no longer
  // allowed). 403 shows the no-access page; 401 leaves it to the banner.
  const clearAll = useCallback(() => {
    seqRef.current++;
    setEntries([]); setSelected(null); setRetentionOpen(false); setConfirmShorten(null);
    // Only reset filters that are set: a fresh {} would retrigger loadFirst
    // through queryFor, and a 403 would then loop.
    setFilters((f) => (Object.keys(f).length ? {} : f));
    setFromText((v) => (v ? "" : v)); setToText((v) => (v ? "" : v));
    setPersonFilter((v) => (v ? null : v)); setTargetFilter((v) => (v ? null : v));
    setMoreError(""); setHasMore(false); setNextCursor(null); setError("");
    setPruned(undefined); setEntriesFiltered(false); setLoadedOrder("newest");
  }, []);
  const onAuthError = useCallback((e: unknown): boolean => {
    if (!isAuditUnauthorized(e) && !isAuditForbidden(e)) return false;
    forgetAuditAccess();
    clearAll();
    setState(isAuditForbidden(e) ? "forbidden" : "loading");
    return true;
  }, [clearAll]);

  useEffect(() => { if (authExpired) clearAll(); }, [authExpired, clearAll]);

  const queryFor = useCallback((f: AuditFilters, ord: "newest" | "oldest"): AuditQuery => ({
    ...f,
    ...(personFilter ? { issuer: personFilter.issuer, subject: personFilter.subject } : {}),
    ...(targetFilter ? { target_kind: targetFilter.kind, target_id: targetFilter.id } : {}),
    order: ord, limit: PAGE_SIZE,
  }), [personFilter, targetFilter]);

  const loadFirst = useCallback(async () => {
    if (authExpired) return; // Signed out: asking again would only get a 401.
    const my = ++seqRef.current;
    setState("loading"); setEntries([]); setSelected(null); setMoreError(""); setLoadingMore(false);
    setPruned(undefined); setEntriesFiltered(false); setLoadedOrder(order);
    const wasFiltered = Object.values(filters).some(Boolean) || !!personFilter || !!targetFilter;
    try {
      const r = await api.auditLog(queryFor(filters, order));
      if (seqRef.current !== my) return;
      setEntries(r.entries); setEntriesFiltered(wasFiltered); setHasMore(!!r.has_more); setNextCursor(r.next_cursor ?? null);
      if (r.retention_days !== undefined) setRetention(r.retention_days);
      setPruned(r.pruned); // Keep null (nothing ever pruned) apart from undefined (field absent).
      setState("ok");
    } catch (e) {
      if (seqRef.current !== my) return;
      if (onAuthError(e)) return;
      setEntries([]);
      if (isAuditDisabled(e)) setState("disabled");
      else if (isAuditUnavailable(e)) setState("unavailable");
      else { setError(errText(e)); setState("failed"); }
    }
  }, [queryFor, filters, order, onAuthError, authExpired, personFilter, targetFilter]);

  useEffect(() => {
    if (!authExpired) void loadFirst();
    return () => { seqRef.current++; setEntries([]); setSelected(null); };
  }, [loadFirst]);

  const loadMore = useCallback(async () => {
    if (!hasMore || nextCursor == null || loadingMore) return;
    const my = ++seqRef.current;
    const cursor = nextCursor;
    setLoadingMore(true); setMoreError("");
    try {
      const q = queryFor(filters, order);
      if (order === "newest") q.before = cursor; else q.after = cursor;
      const r = await api.auditLog(q);
      if (seqRef.current !== my) return;
      setEntries((prev) => [...prev, ...r.entries.filter((e) => !prev.some((p) => p.seq === e.seq))]);
      setHasMore(!!r.has_more); setNextCursor(r.next_cursor ?? null);
      if (r.pruned !== undefined) setPruned(r.pruned); // null stays null; an absent field leaves the first page's answer.
    } catch (e) {
      if (seqRef.current !== my) return;
      if (onAuthError(e)) return;
      setMoreError(errText(e));
    } finally {
      if (seqRef.current === my) setLoadingMore(false);
    }
  }, [hasMore, nextCursor, loadingMore, queryFor, filters, order, onAuthError]);

  const sentinelRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (state !== "ok" || !hasMore || moreError) return;
    const el = sentinelRef.current;
    if (!el) return;
    const io = new IntersectionObserver((es) => { if (es[0].isIntersecting) void loadMore(); }, { rootMargin: "400px" });
    io.observe(el);
    return () => io.disconnect();
  }, [state, hasMore, nextCursor, moreError, loadMore]);

  const anyFilter = Object.values(filters).some(Boolean) || !!personFilter || !!targetFilter;
  // One pass over the loaded entries; a hole above max_deleted_seq is a
  // deletion other than by age. Suppressed while any filter is on, or
  // while the shown entries themselves came from a filtered answer
  // (they can lag the filter state by one render after clearing).
  const missingNotes = useMemo(
    () => missingEntryNotes(entries, pruned, anyFilter || entriesFiltered, { order: loadedOrder, hasMore }),
    [entries, pruned, anyFilter, entriesFiltered, loadedOrder, hasMore],
  );
  const missingByIndex = useMemo(
    () => new Map(missingNotes.filter((n) => n.index >= 0).map((n) => [n.index, n])),
    [missingNotes],
  );
  const startMissing = missingNotes.find((n) => n.index === -1);

  const clearFilters = () => {
    setFilters({}); setFromText(""); setToText(""); setPersonFilter(null); setTargetFilter(null);
  };

  const saveRetention = async (days: number | null) => {
    setSaving(true); setSaveError("");
    try {
      const r = await api.setAuditLogRetention(days);
      if (!mountedRef.current) return; // The page is gone: no state, no reload.
      setRetention(r.retention_days);
      setRetentionOpen(false); setConfirmShorten(null);
      await loadFirst();
    } catch (e) {
      if (!mountedRef.current) return;
      if (onAuthError(e)) throw e;
      setSaveError(errText(e));
      setEditDays(retention == null ? "" : String(retention));
      setEditKeepAll(retention == null);
      throw e;
    } finally { if (mountedRef.current) setSaving(false); }
  };

  const onSaveRetention = async (): Promise<boolean> => {
    if (editKeepAll) {
      if (retention === null) { setRetentionOpen(false); return true; }
      try { await saveRetention(null); return true; } catch { return false; }
    }
    const days = Number(editDays);
    if (!isValidRetention(days)) { setSaveError("Enter a whole number of days from 30 to 3650, or keep everything."); return false; }
    if (retention !== undefined && days === retention) { setRetentionOpen(false); return true; }
    if (retention === null || (retention !== undefined && days < retention)) { setConfirmShorten(days); return false; }
    try { await saveRetention(days); return true; } catch { return false; }
  };

  const openRetention = () => {
    setEditDays(retention == null ? "" : String(retention));
    setEditKeepAll(retention === null);
    setSaveError("");
    setRetentionOpen(true);
  };

  const noAccess = (title: string, body: string, testid: string) => (
    <>
      <div className="header ph-no-capture"><h1>Audit log</h1></div>
      <div className="screen scroll ph-no-capture">
        <EmptyState title={title} testid={testid}>{body}</EmptyState>
      </div>
    </>
  );

  if (authExpired) return (
    <>
      <div className="header ph-no-capture"><h1>Audit log</h1></div>
      <div className="screen scroll ph-no-capture"><p className="faint">Sign in again to see the audit log.</p></div>
    </>
  );
  if (state === "forbidden") return noAccess("Only admins of this Quark can see the audit log",
    "The audit log lists who did what, with sign-in ids. Ask an admin of this Quark to read it.", "audit-no-access");
  if (state === "disabled") return noAccess("The audit log is not available here",
    "This way in checks nobody, so the log is not shown here. It is only shown where sign-ins are checked.", "audit-disabled");
  if (state === "unavailable") return noAccess("This Quark does not offer an audit log",
    "This version of Quark has no audit log. Update Quark to see one.", "audit-unavailable");

  const projectOptions = Object.values(projects).sort((a, b) => a.name.localeCompare(b.name));

  return (
    <>
      <div className="header ph-no-capture">
        <h1>Audit log</h1>
        <span className="spacer" />
        <Select value={order} onValueChange={(v) => setOrder(v as "newest" | "oldest")} aria-label="Order" testid="audit-order" noCapture className="w-28 min-w-0 max-w-[5rem] sm:max-w-none sm:w-44">
          <option value="newest">Newest first</option>
          <option value="oldest">Oldest first</option>
        </Select>
      </div>
      <div className="screen scroll ph-no-capture">
        <div className="mx-auto max-w-[1200px] px-4 py-4">
          {retention !== undefined && (
            <p className="flex flex-wrap items-center gap-x-3 gap-y-1" data-testid="audit-intro">
              <span>{retentionWords(retention)}</span>
              <Button onClick={openRetention} data-testid="audit-retention-change">Change</Button>
              <span className="faint">This log is kept inside Quark and is not proof against tampering.</span>
            </p>
          )}

          <form className="mb-3 flex flex-wrap items-end gap-3" aria-label="Filter the audit log"
            onSubmit={(e) => { e.preventDefault(); void loadFirst(); }}>
            <label className="flex min-w-0 flex-col gap-1 text-s">Action
              <Select value={filters.action ?? ""} onValueChange={(v) => setFilters((f) => ({ ...f, action: v || undefined }))} aria-label="Action" testid="audit-filter-action" noCapture className="w-full sm:w-48">
                {ACTIONS.map((a) => <option key={a || "any"} value={a}>{a ? ACTION_LABELS[a] : "Any action"}</option>)}
              </Select>
            </label>
            <label className="flex min-w-0 flex-col gap-1 text-s">Result
              <Select value={filters.result ?? ""} onValueChange={(v) => setFilters((f) => ({ ...f, result: v || undefined }))} aria-label="Result" testid="audit-filter-result" noCapture className="w-full sm:w-36">
                {RESULTS.map((r) => <option key={r || "any"} value={r}>{RESULT_LABELS[r]}</option>)}
              </Select>
            </label>
            <label className="flex min-w-0 flex-col gap-1 text-s">Project
              <Select value={filters.project_id ?? ""} onValueChange={(v) => setFilters((f) => ({ ...f, project_id: v || undefined }))} aria-label="Project" testid="audit-filter-project" noCapture className="w-full sm:w-52">
                <option value="">Any Project</option>
                {projectOptions.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
                {filters.project_id && !projectOptions.some((p) => p.id === filters.project_id) && (
                  <option value={filters.project_id}>{filters.project_id} (id)</option>
                )}
              </Select>
            </label>
            <label className="flex min-w-0 flex-col gap-1 text-s">From
              <TextInput type="datetime-local" className="w-full sm:w-auto" value={fromText} onChange={(e) => { setFromText(e.target.value); setFilters((f) => ({ ...f, from: localToIso(e.target.value) })); }} data-testid="audit-filter-from" />
            </label>
            <label className="flex min-w-0 flex-col gap-1 text-s">To
              <TextInput type="datetime-local" className="w-full sm:w-auto" value={toText} onChange={(e) => { setToText(e.target.value); setFilters((f) => ({ ...f, to: localToIso(e.target.value) })); }} data-testid="audit-filter-to" />
            </label>
            {anyFilter && <Button onClick={clearFilters} data-testid="audit-filter-clear">Clear filters</Button>}
          </form>

          {(personFilter || targetFilter) && (
            <div className="mb-3 flex flex-wrap gap-2" data-testid="audit-filter-chips" aria-label="Active filters">
              {personFilter && (
                <span className="inline-flex max-w-full min-w-0 items-center gap-2 rounded-full border border-line-2 px-3 py-1 text-s" data-testid="audit-chip-person">
                  <Fit className="min-w-0">Only {personFilter.label}</Fit>
                  <button type="button" aria-label="Remove person filter" onClick={() => setPersonFilter(null)}
                    className="shrink-0 border-0 bg-transparent px-1 text-s leading-none focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent">✕</button>
                </span>
              )}
              {targetFilter && (
                <span className="inline-flex max-w-full min-w-0 items-center gap-2 rounded-full border border-line-2 px-3 py-1 text-s" data-testid="audit-chip-target">
                  <Fit className="min-w-0">Only {targetFilter.label}</Fit>
                  <button type="button" aria-label="Remove target filter" onClick={() => setTargetFilter(null)}
                    className="shrink-0 border-0 bg-transparent px-1 text-s leading-none focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent">✕</button>
                </span>
              )}
            </div>
          )}

          {state === "loading" && <p className="faint" data-testid="audit-loading">Loading the audit log…</p>}
          {state === "failed" && (
            <div className="flex flex-col gap-3" data-testid="audit-failed">
              <p className="form-error" role="alert">The audit log could not be loaded: {error}</p>
              <div><Button onClick={() => void loadFirst()}>Try again</Button></div>
            </div>
          )}
          {state === "ok" && entries.length === 0 && (
            <div>
              <EmptyState title={anyFilter ? "No entries match" : "Nothing recorded yet"} testid="audit-empty">
                {anyFilter ? "No entries match these filters. Clear a filter to see more." : "Nothing has been recorded yet."}
              </EmptyState>
              {pruned && <p className="faint mt-2 text-center" data-testid="audit-pruned-note">{prunedNote(pruned)}</p>}
            </div>
          )}
          {state === "ok" && entries.length > 0 && (
            <>
              <ul className="m-0 list-none p-0" data-testid="audit-list" aria-label="Audit entries">
                <li className="hidden md:grid md:grid-cols-[150px_minmax(0,1.3fr)_minmax(0,1.2fr)_minmax(0,1.2fr)_minmax(0,1.2fr)_110px] md:gap-3 md:border-b md:border-line md:px-3 md:py-2 md:text-xs md:font-semibold md:text-faint" aria-hidden="true">
                  <span>When</span><span>What</span><span>Who</span><span>Accountable</span><span>On</span><span>Result</span>
                </li>
                {startMissing && (
                  <li className="border-b border-line px-3 py-3 text-s text-dim" data-testid="audit-missing">
                    {startMissing.text}
                  </li>
                )}
                {entries.flatMap((e, index) => {
                  const t = timeWords(e.ts);
                  const ps = pillState(e.result);
                  const row = (
                    <li key={e.seq} className="border-b border-line">
                      <button type="button" className="flex w-full cursor-pointer flex-col items-start gap-0.5 border-0 bg-transparent px-3 py-3 text-left hover:bg-selection focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent md:grid md:grid-cols-[150px_minmax(0,1.3fr)_minmax(0,1.2fr)_minmax(0,1.2fr)_minmax(0,1.2fr)_110px] md:items-baseline md:gap-3"
                        onClick={() => setSelected(e)} data-testid="audit-entry" data-seq={e.seq}>
                        <span className="text-s" title={t.title}>{t.text}</span>
                        <span className="min-w-0 text-s"><Fit as="div" lines={2}>{entryWhatWords(e)}</Fit>
                          {e.unknown_format && <span className="text-dim"> · from a newer Quark</span>}
                          {countWords(e.count) && <span className="text-dim"> · {countWords(e.count)}</span>}
                        </span>
                        <span className="min-w-0 text-s">
                          <Fit as="div" lines={2}>{e.actor.kind === "person" ? listPersonDisplay(e.actor) : actorWords(e.actor)}</Fit>
                          {e.actor.kind === "person" && <span className="block text-dim">{proofLine(e.actor)}</span>}
                        </span>
                        <span className="min-w-0 text-s">
                          {e.accountable.source === "not_known" || e.accountable.source === "not_recorded"
                            ? <Fit as="div" lines={2}>Not known</Fit>
                            : samePerson(e.actor, e.accountable)
                            ? <><Fit as="div" lines={2}>Same person</Fit><span className="block text-dim">{proofLine(e.accountable)}</span></>
                            : <><Fit as="div" lines={2}>{listPersonDisplay(e.accountable)}</Fit><span className="block text-dim">{proofLine(e.accountable)}</span></>}
                        </span>
                        <span className="min-w-0 text-s"><Fit as="div" lines={2}>{targetWords(e, nameFor)}</Fit></span>
                        <span className="min-w-0">{ps ? <><span className="hidden sm:inline-flex"><StatePill state={ps} label={resultWords(e.result)} /></span><span className="sm:hidden">{resultWords(e.result)}</span></> : resultWords(e.result)}</span>
                      </button>
                    </li>
                  );
                  const missing = missingByIndex.get(index);
                  return missing ? [row, (
                    <li key={`missing-${e.seq}`} className="border-b border-line px-3 py-3 text-s text-dim" data-testid="audit-missing">
                      {missing.text}
                    </li>
                  )] : [row];
                })}
              </ul>
              {hasMore && (
                <div className="flex flex-col items-center gap-2 py-4">
                  <Button onClick={() => void loadMore()} disabled={loadingMore} data-testid="audit-load-more">
                    {loadingMore ? "Loading…" : "Load more entries"}
                  </Button>
                  {moreError && (
                    <div className="flex items-center gap-3" data-testid="audit-load-more-error">
                      <span className="form-error" role="alert">{moreError}</span>
                      <Button onClick={() => void loadMore()}>Try again</Button>
                    </div>
                  )}
                </div>
              )}
              <div ref={sentinelRef} aria-hidden="true" />
              {pruned && <p className="faint mt-4" data-testid="audit-pruned-note">{prunedNote(pruned)}</p>}
            </>
          )}
        </div>
      </div>

      <Drawer open={!!selected} onOpenChange={(o) => { if (!o) setSelected(null); }} noCapture
        title={selected ? entryWhatWords(selected) : ""} kicker="Audit entry" testid="audit-details"
        footer={selected ? (
          <>
            {samePerson(selected.actor, selected.accountable) && selected.actor.issuer && selected.actor.subject ? (
              <Button onClick={() => { setPersonFilter({ issuer: selected.actor.issuer!, subject: selected.actor.subject!, label: listPersonDisplay(selected.actor) }); setSelected(null); }} data-testid="audit-only-person">Only this person</Button>
            ) : (
              <>
                {selected.actor.issuer && selected.actor.subject && (
                  <Button onClick={() => { setPersonFilter({ issuer: selected.actor.issuer!, subject: selected.actor.subject!, label: listPersonDisplay(selected.actor) }); setSelected(null); }} data-testid="audit-only-person">Only this person</Button>
                )}
                {selected.accountable.issuer && selected.accountable.subject && (
                  <Button onClick={() => { setPersonFilter({ issuer: selected.accountable.issuer!, subject: selected.accountable.subject!, label: listPersonDisplay(selected.accountable) }); setSelected(null); }} data-testid="audit-only-accountable">Only this person (accountable)</Button>
                )}
              </>
            )}
            <Button onClick={() => { setTargetFilter({ kind: selected.target_kind, id: selected.target_id, label: targetWords(selected, nameFor) }); setSelected(null); }} data-testid="audit-only-target">Only this target</Button>
            {selected.project_id && (
              <Button onClick={() => { setFilters((f) => ({ ...f, project_id: selected.project_id! })); setSelected(null); }} data-testid="audit-only-project">Only this Project</Button>
            )}
          </>
        ) : undefined}>
        {selected && <AuditDetails e={selected} nameFor={nameFor} />}
      </Drawer>

      <Dialog open={retentionOpen} onOpenChange={setRetentionOpen} noCapture title="How long to keep entries"
        keep="Cancel" action="Save" form onAction={onSaveRetention} running="Saving…" testid="audit-retention-dialog">
        <div className="flex flex-col gap-3">
          <p>Changing this is recorded in the audit log. Shortening it deletes older entries for good at the next daily clean-up.</p>
          <label className="flex flex-col gap-1 text-s">Days to keep
            <TextInput type="number" min={30} max={3650} step={1} value={editDays} disabled={editKeepAll}
              onChange={(e) => setEditDays(e.target.value)} data-testid="audit-retention-days" />
          </label>
          <label className="flex items-center gap-2 text-s">
            <input type="checkbox" checked={editKeepAll} onChange={(e) => setEditKeepAll(e.target.checked)} data-testid="audit-retention-keep-all" />
            Keep everything
          </label>
          {saveError && <p className="form-error" role="alert" data-testid="audit-retention-error">{saveError}</p>}
        </div>
      </Dialog>

      <Dialog open={confirmShorten !== null} onOpenChange={(o) => { if (!o) setConfirmShorten(null); }} noCapture
        title="Shorten how long audit entries are kept?"
        keep="Keep the current period" action="Shorten and delete older entries" danger
        onAction={async () => {
          if (confirmShorten === null) return true;
          try { await saveRetention(confirmShorten); return true; }
          catch { setConfirmShorten(null); return true; }
        }}
        consequences={confirmShorten !== null ? [
          <>Entries older than <b>{timeWords(retentionCutoff(confirmShorten).toISOString()).text}</b> will be deleted for good at the next daily clean-up.</>,
          <>This change is recorded in the audit log.</>,
        ] : undefined} testid="audit-retention-confirm">
        Shortening from {retentionShort(retention)} to {confirmShorten !== null ? retentionShort(confirmShorten) : ""} removes entries for good. This cannot be undone.
      </Dialog>
    </>
  );
}

type PersonRow = AuditEntry["actor"] | AuditEntry["accountable"];

function personGroupRows(heading: string, p: PersonRow | null | undefined, why?: string): [string, React.ReactNode][] {
  if (!p) return [];
  const rows: [string, React.ReactNode][] = [];
  const add = (label: string, value: React.ReactNode | null | undefined) => {
    if (value !== null && value !== undefined && value !== "") rows.push([label, value]);
  };
  add("Name", p.name?.trim() ? p.name : null);
  add("Email", p.email?.trim() ? p.email : null);
  add("How confirmed", proofLine(p));
  if (why) add("Why", why);
  add("Sign-in service", p.issuer);
  add("Person id", p.subject);
  if ("device_id" in p) add("Device id", p.device_id);
  if (!rows.length) rows.push([heading, "Not known"]);
  return rows;
}

function AuditDetails({ e, nameFor }: { e: AuditEntry; nameFor: (kind: string, id: string) => string | null | undefined }) {
  const t = timeWords(e.ts);
  const actorIsPerson = e.actor.kind === "person";
  const accountableIsPerson = !!(e.accountable.name || e.accountable.email || e.accountable.subject);
  const unconfirmed = (actorIsPerson && !e.actor.proven) || (accountableIsPerson && !e.accountable.proven);
  const rows: [string, React.ReactNode][] = [
    ["When", <span title={t.title}>{t.text} (exact: {t.title})</span>],
    ["What", <>{entryWhatWords(e)} <span className="text-faint">({e.action})</span></>],
    ["Result", resultWords(e.result)],
    ["On", <>{targetWords(e, nameFor)} <span className="text-faint">({e.target_kind} · {e.target_id})</span></>],
    ["Project", e.project_id ? (nameFor("project", e.project_id) ?? e.project_id) : "Whole Quark"],
    ["Entry number", String(e.seq)],
    ["Entry id", e.id],
    ["Format", e.unknown_format ? `Version ${e.format_version} — from a newer Quark; common fields only` : `Version ${e.format_version}`],
  ];
  if (countWords(e.count)) rows.push(["How many", countWords(e.count)!]);
  if (e.before) rows.push(["Owner before", <span>Sign-in service: {e.before.issuer ?? "Not known"} · Person id: {e.before.subject ?? "Not known"} · Proof: {e.before.proof ?? "Not known"}</span>]);
  if (e.after) rows.push(["Owner after", <span>Sign-in service: {e.after.issuer ?? "Not known"} · Person id: {e.after.subject ?? "Not known"} · Proof: {e.after.proof ?? "Not known"}</span>]);
  const accountableWhy = accountableSourceWords(e.accountable.source);
  return (
    <div className="flex flex-col gap-4" data-testid="audit-details-body">
      <h3 className="m-0 text-s font-semibold">Who</h3>
      {personGroupRows("Who", e.actor).length ? <Facts rows={personGroupRows("Who", e.actor)} /> : <p className="faint">Not known</p>}
      <h3 className="m-0 text-s font-semibold">Accountable</h3>
      {personGroupRows("Accountable", e.accountable, accountableIsPerson ? accountableWhy : undefined).length
        ? <Facts rows={personGroupRows("Accountable", e.accountable, accountableIsPerson ? accountableWhy : undefined)} />
        : <p className="faint">Not known</p>}
      {unconfirmed && <p className="faint" data-testid="audit-unconfirmed-help">Not confirmed by a sign-in: nobody checked who this person is. An agent calling Quark directly is recorded this way too, so an entry can look as if the owner did it.</p>}
      {e.unknown_format && <p className="faint">This entry comes from a newer Quark. Only the fields above are shown; nothing has been guessed.</p>}
      <h3 className="m-0 text-s font-semibold">Entry</h3>
      <Facts rows={rows} />
      {actorIsPerson && e.actor.name && e.actor.proof === "declared" && (
        <p className="faint">The name sent for this entry was “{e.actor.name}”, but it was not checked.</p>
      )}
    </div>
  );
}
