// Web search for OpenCode workers (quark-el2): one Quark-wide switch in the
// app-wide Dispatch page, beside Harness defaults and the classifier key —
// the app-wide worker settings, not a Project's. A key is kept only in this
// component's memory: never in a draft, storage, address, log or analytics
// (SecretField is ph-no-capture, password, autocomplete off), and is
// emptied after saving. The section is keyed by connection and sign-in by
// its parent, so a change of either unmounts it and drops every draft; an
// in-flight save from a former view is dropped by generation. Server error
// text is never shown as it comes; refusals are mapped to words here.
import React, { useCallback, useEffect, useRef, useState } from "react";
import { ApiError, api, NotAvailable, type WebSearchProvider, type WebSearchState } from "../api";
import { openExternal } from "../links";
import {
  dailyLimitProblem, keyProblemWords, keyStatusWords, keyValueProblem, lastProblemWords,
  limitReachedWords, missingSelectionWords, noKeyWhileOnWords, policyUrl, providerCountWords,
  removalConsequence, resetsWords, selectedProvider, stoppedWords, totalWords, unavailableWords,
  waitingWords, WEB_SEARCH_KEYS_KEPT_LINE, WEB_SEARCH_ON_LINE, WEB_SEARCH_SCOPE_LINE,
  WEB_SEARCH_TRANSCRIPT_LINE, UNKNOWN_PROBLEM, webSearchVisibility, workerHostsWords,
} from "../webSearchWords";
import { Button, Dialog, Field, FieldError, FieldHint, FormError, SecretField, Select, TextInput, Toggle } from "../ui";

/** A refusal in words, never the server's text as it comes. */
function writeError(e: unknown): { message: string } {
  if (e instanceof ApiError) {
    if (e.status === 403 || e.code === "forbidden") return { message: "Only an administrator can change web search." };
    if (e.code === "key_missing") return { message: "Web search needs a selected provider with a saved key first." };
    if (e.code === "keychain_disabled") return { message: "This Quark has no place to keep keys." };
    if (e.code === "unavailable") return { message: "Web search is not available right now." };
    if (e.code === "invalid") return { message: "That did not check out. Check what you entered and try again." };
  }
  return { message: UNKNOWN_PROBLEM };
}

export function WebSearchSection({ onHide }: { onHide?: () => void }) {
  const [state, setState] = useState<WebSearchState | null>(null);
  const [gone, setGone] = useState(false);
  const [loadErr, setLoadErr] = useState(false);
  const [refreshErr, setRefreshErr] = useState(false);
  const [busy, setBusy] = useState(false);
  const [saving, setSaving] = useState<Record<string, boolean>>({});
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [removeFor, setRemoveFor] = useState<WebSearchProvider | null>(null);
  const [limitText, setLimitText] = useState<string | null>(null);
  const seqRef = useRef(0);
  const loadedRef = useRef(false);
  const genRef = useRef(0);
  useEffect(() => () => { genRef.current++; }, []);

  // Only the newest request sets the state; a failed re-read keeps what is on screen.
  const load = useCallback(async () => {
    const my = ++seqRef.current;
    setLoadErr(false); setRefreshErr(false);
    try {
      const next = await api.webSearch();
      if (my !== seqRef.current) return;
      loadedRef.current = true;
      setState(next);
    } catch (e) {
      if (my !== seqRef.current) return;
      if (e instanceof NotAvailable) { setGone(true); onHide?.(); }
      else if (loadedRef.current) setRefreshErr(true);
      else setLoadErr(true);
    }
  }, [onHide]);

  useEffect(() => { void load(); }, [load]);
  useEffect(() => {
    const onVisible = () => { if (document.visibilityState === "visible") void load(); };
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, [load]);

  const visibility = state ? webSearchVisibility(state) : "full";
  useEffect(() => { if (visibility === "hidden") onHide?.(); }, [visibility, onHide]);

  if (gone) return null;
  if (loadErr) return (
    <div className="flex flex-col items-start gap-2 py-6" data-testid="web-search">
      <FormError>Web search could not be loaded.</FormError>
      <Button onClick={() => void load()} data-testid="web-search-retry">Try again</Button>
    </div>
  );
  if (!state) return <p className="font-sans text-s text-dim" data-testid="web-search-loading">Loading web search…</p>;

  if (visibility === "hidden") return null;
  if (visibility === "inert") return (
    <section className="flex flex-col gap-2" data-testid="web-search" aria-labelledby="web-search-title">
      <h2 id="web-search-title" className="m-0 font-sans text-control font-semibold text-fg">Web search</h2>
      <p className="m-0 font-sans text-s text-dim">{unavailableWords(state.unavailable_reason)}</p>
    </section>
  );

  const editable = state.can_change;
  const sel = selectedProvider(state);
  const missing = missingSelectionWords(state);
  const setErr = (k: string, v: string | null) => setErrors((e) => { const n = { ...e }; if (v) n[k] = v; else delete n[k]; return n; });

  const patch = async (patchBody: { enabled?: boolean; provider?: string; daily_limit?: number }, errKey: string) => {
    const gen = genRef.current;
    setBusy(true); setErr(errKey, null);
    try {
      const next = await api.updateWebSearch(patchBody);
      if (genRef.current === gen) setState(next);
    } catch (e) {
      if (genRef.current !== gen) return;
      setErr(errKey, writeError(e).message);
      void load();
    } finally { if (genRef.current === gen) setBusy(false); }
  };

  const toggle = (on: boolean) => {
    if (on && missing) { setErr("enable", missing); return; }
    void patch({ enabled: on }, "enable");
  };
  const chooseProvider = (id: string) => {
    const p = state.providers.find((x) => x.id === id);
    if (state.enabled && p && !p.key.saved) { setErr("provider", noKeyWhileOnWords(p)); return; }
    void patch({ provider: id }, "provider");
  };
  const saveKey = async (p: WebSearchProvider) => {
    const gen = genRef.current;
    const value = (drafts[p.id] ?? "").trim();
    const problem = keyValueProblem(value);
    if (problem) { setErr(`key-${p.id}`, problem); return; }
    setSaving((s) => ({ ...s, [p.id]: true })); setErr(`key-${p.id}`, null);
    try {
      const next = await api.saveWebSearchKey(p.id, value);
      if (genRef.current !== gen) return;
      setState(next);
      setDrafts((d) => { const n = { ...d }; delete n[p.id]; return n; });
    } catch (e) {
      if (genRef.current !== gen) return;
      setErr(`key-${p.id}`, writeError(e).message); void load();
    } finally { if (genRef.current === gen) setSaving((s) => ({ ...s, [p.id]: false })); }
  };
  const removeKey = async (p: WebSearchProvider) => {
    const gen = genRef.current;
    setBusy(true); setErr(`key-${p.id}`, null);
    try {
      const next = await api.removeWebSearchKey(p.id);
      if (genRef.current !== gen) return;
      setState(next);
      setDrafts((d) => { const n = { ...d }; delete n[p.id]; return n; });
    } catch (e) {
      if (genRef.current !== gen) return;
      setErr(`key-${p.id}`, writeError(e).message); void load();
    } finally { if (genRef.current === gen) setBusy(false); }
  };
  const retry = async (p: WebSearchProvider) => {
    const gen = genRef.current;
    setBusy(true); setErr(`retry-${p.id}`, null);
    try { const next = await api.retryWebSearch(p.id); if (genRef.current === gen) setState(next); }
    catch (e) { if (genRef.current !== gen) return; setErr(`retry-${p.id}`, writeError(e).message); void load(); }
    finally { if (genRef.current === gen) setBusy(false); }
  };
  const saveLimit = () => {
    const n = Number(limitText);
    const problem = dailyLimitProblem(n);
    if (problem) { setErr("limit", problem); return; }
    void patch({ daily_limit: n }, "limit").then(() => setLimitText(null));
  };
  const limitChanged = limitText !== null && limitText.trim() !== "" && limitText !== String(state.daily_limit);

  const noticeFor = (p: WebSearchProvider | null, where: "switch" | "card" = "card") => p && (
    <div className="flex min-w-0 flex-col gap-1" data-testid={where === "switch" ? `web-search-switch-notice-${p.id}` : `web-search-notice-${p.id}`} data-kind={where}>
      <p className="m-0 font-sans text-s break-words text-dim">{p.notice}</p>
      <p className="m-0 font-sans text-s break-words text-dim">{p.data_use}</p>
      {policyUrl(p.policy_url) && (
        <button type="button" className="cursor-pointer self-start border-0 bg-transparent p-0 font-sans text-s text-link hover:underline"
          data-testid={`web-search-policy-${p.id}`}
          onClick={() => void openExternal(p.policy_url)}>
          {p.name} privacy policy
        </button>
      )}
    </div>
  );

  return (
    <section className="ph-no-capture flex min-w-0 flex-col gap-5" data-testid="web-search" aria-labelledby="web-search-title">
      {refreshErr && (
        <div className="flex flex-wrap items-center gap-3" data-testid="web-search-refresh-error">
          <FormError>Web search could not be refreshed. The state shown may be out of date.</FormError>
          <Button kind="quiet" onClick={() => void load()}>Try again</Button>
        </div>
      )}
      <div className="flex min-w-0 flex-col gap-1">
        <h2 id="web-search-title" className="m-0 font-sans text-control font-semibold text-fg">Web search for OpenCode workers</h2>
        <p className="m-0 font-sans text-s text-dim">{WEB_SEARCH_SCOPE_LINE}</p>
      </div>

      <div className="flex min-w-0 flex-col gap-3">
        <div className="flex flex-wrap items-center gap-3">
          {editable
            ? <Toggle checked={state.enabled} disabled={busy} onCheckedChange={toggle} label="Web search for OpenCode workers" testid="web-search-enabled" />
            : <span className="font-sans text-s text-fg" data-testid="web-search-enabled">{state.enabled ? "On" : "Off"}</span>}
        </div>
        {sel ? noticeFor(sel, "switch")
          : <p className="m-0 font-sans text-s text-dim">Pick a provider below to see what its service does with search words.</p>}
        <FieldHint>{WEB_SEARCH_ON_LINE} {WEB_SEARCH_KEYS_KEPT_LINE} {WEB_SEARCH_TRANSCRIPT_LINE}</FieldHint>
        {errors.enable && <FieldError data-testid="web-search-enable-error">{errors.enable}</FieldError>}
      </div>

      <div className="flex min-w-0 flex-col gap-2">
        <span className="font-sans text-control font-medium text-fg">Provider</span>
        {editable ? (
          <Select value={state.provider ?? ""} aria-label="Provider" testid="web-search-provider" className="w-full min-w-0 max-w-xs"
            onValueChange={chooseProvider}>
            <option value="" disabled>Pick a provider</option>
            {state.providers.map((p) => (
              <option key={p.id} value={p.id} disabled={state.enabled && !p.key.saved}>{p.name}</option>
            ))}
          </Select>
        ) : (
          <span className="font-sans text-s text-fg" data-testid="web-search-provider">{sel ? sel.name : "No provider selected"}</span>
        )}
        {errors.provider && <FieldError data-testid="web-search-provider-error">{errors.provider}</FieldError>}
        {state.enabled && state.providers.filter((p) => !p.key.saved).map((p) => (
          <FieldHint key={p.id}>{noKeyWhileOnWords(p)}</FieldHint>
        ))}
        {!state.enabled && !sel && <FieldHint>Save a key for a provider, pick it, then turn the switch on.</FieldHint>}
      </div>

      {state.providers.map((p) => {
        const waiting = p.key.saved && p.waiting_until && new Date(p.waiting_until).getTime() > Date.now() ? waitingWords(p.waiting_until) : null;
        const lastProblem = p.key.saved ? lastProblemWords(p.last_problem, p.name) : null;
        const isSaving = !!saving[p.id];
        return (
          <div key={p.id} className="flex min-w-0 flex-col gap-3 rounded-l border border-line bg-surface-1 p-3" data-testid={`web-search-provider-card-${p.id}`}>
            <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
              <span className="font-sans text-control font-semibold text-fg">{p.name}</span>
              {p.key.saved && <span className="font-sans text-s text-dim" data-testid={`web-search-key-status-${p.id}`}>{keyStatusWords(p.key)}</span>}
              {!p.key.saved && <span className="font-sans text-s text-dim" data-testid={`web-search-no-key-${p.id}`}>No key saved.</span>}
              {p.key.problem && <span className="font-sans text-s text-dim">{keyProblemWords(p.key.problem)}</span>}
              <span className="font-sans text-s text-dim">{providerCountWords(p)}</span>
            </div>
            {noticeFor(p)}
            {p.key.saved && p.stopped && (
              <p className="m-0 font-sans text-s text-dim" data-testid={`web-search-stopped-${p.id}`}>
                {stoppedWords(p.stopped.reason, p.name)}
              </p>
            )}
            {waiting && <p className="m-0 font-sans text-s text-dim" data-testid={`web-search-waiting-${p.id}`}>{waiting}</p>}
            {lastProblem && <p className="m-0 font-sans text-s text-dim" data-testid={`web-search-last-problem-${p.id}`}>{lastProblem}</p>}
            {p.stopped && p.key.saved && editable && (
              <div className="flex items-center gap-2">
                <Button kind="quiet" disabled={busy} onClick={() => void retry(p)} data-testid={`web-search-retry-${p.id}`}>Try again</Button>
                {errors[`retry-${p.id}`] && <FieldError>{errors[`retry-${p.id}`]}</FieldError>}
              </div>
            )}
            {editable && (
              <div className="flex flex-wrap items-end gap-2">
                <div className="min-w-56 flex-1">
                  <SecretField label={`${p.name} key`} state={isSaving ? "checking" : "idle"}
                    placeholder={p.key.saved ? `Enter a new key to replace the ${p.name} key` : `${p.name} key`}
                    value={drafts[p.id] ?? ""} onChange={(v) => setDrafts((d) => ({ ...d, [p.id]: v }))} testid={`web-search-key-${p.id}`} />
                </div>
                <Button kind="quiet" disabled={busy || isSaving || !(drafts[p.id] ?? "").trim()} onClick={() => void saveKey(p)} data-testid={`web-search-key-save-${p.id}`}>
                  {p.key.saved ? "Replace key" : "Save key"}
                </Button>
                {p.key.saved && <Button kind="quiet" disabled={busy || isSaving} onClick={() => setRemoveFor(p)} data-testid={`web-search-key-remove-${p.id}`}>Remove key</Button>}
              </div>
            )}
            {errors[`key-${p.id}`] && <FieldError data-testid={`web-search-key-error-${p.id}`}>{errors[`key-${p.id}`]}</FieldError>}
          </div>
        );
      })}

      <div className="flex flex-col gap-1">
        <p className="m-0 font-sans text-s text-fg" data-testid="web-search-total">{totalWords(state)}</p>
        {limitReachedWords(state) && <p className="m-0 font-sans text-s text-dim" data-testid="web-search-limit-reached">{limitReachedWords(state)}</p>}
        {resetsWords(state.resets_at) && <p className="m-0 font-sans text-s text-dim">{resetsWords(state.resets_at)}</p>}
        {workerHostsWords(state.worker_hosts) && <p className="m-0 font-sans text-s text-dim">{workerHostsWords(state.worker_hosts)}</p>}
        {editable ? (
          <>
            <div className="mt-2 flex flex-wrap items-end gap-2">
              <div className="w-44 min-w-0">
                <Field label="Daily limit">
                  <TextInput type="number" min={1} max={10000} step={1} value={limitText ?? String(state.daily_limit)} aria-label="Daily limit"
                    data-testid="web-search-limit" onChange={(e) => setLimitText(e.target.value)} />
                </Field>
              </div>
              <Button kind="quiet" disabled={busy || !limitChanged} onClick={saveLimit} data-testid="web-search-limit-save">Save limit</Button>
              {errors.limit && <FieldError data-testid="web-search-limit-error">{errors.limit}</FieldError>}
            </div>
            <FieldHint>Searches per day, counted by UTC day.</FieldHint>
          </>
        ) : (
          <p className="m-0 font-sans text-s text-dim">Daily limit: {state.daily_limit}</p>
        )}
      </div>

      <Dialog open={!!removeFor} onOpenChange={(o) => { if (!o) setRemoveFor(null); }} noCapture danger
        title={removeFor ? `Remove the ${removeFor.name} key?` : "Remove key?"}
        keep="Keep the key" action={removeFor ? `Remove the ${removeFor.name} key` : "Remove key"} running="Removing…"
        consequences={removeFor ? removalConsequence(removeFor, state).map((c) => <>{c}</>) : undefined}
        testid="web-search-remove-dialog"
        onAction={async () => { if (removeFor) { await removeKey(removeFor); } setRemoveFor(null); }}>
        The key is removed from Quark. You can save a new one at any time.
      </Dialog>
    </section>
  );
}
