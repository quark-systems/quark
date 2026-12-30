// Each start of one agent, newest first: what it is, when, why it
// started, who started it, who is accountable, and the harness and
// model when known. One shared part for a worker's "Why this agent"
// tab and for Project settings (the coordinator's own starts).
//
// A start with a person (confirmed by a sign-in, or with a proof
// this version does not know) shows as before, with who started it
// and who is accountable. A plain start — the person only declared,
// not known, or missing — shows only when, why, the agent and the
// model, with no person at all. The one
// quiet case is a lone first start (cause `spawn`) read to the end of
// the list: a single plain start adds no section, but two or more, or
// one with another cause, show. No entries, or an older Quark that
// answers 404/501, shows nothing too; any other failure shows one
// quiet line with Retry. There is no event for a recorded start, so
// when the watched task changes the list is read again a little
// later, at most three times with growing waits, and stops as soon
// as a newer entry is there. No polling while idle.
// A late answer never lands after the sign-in, connection, task or
// view changed: the sign-in guard, the mount flag and a generation
// counter hold it back. A failed re-read or "Show more" never throws
// a good list away. Names live under `data-person-text` on the
// section, so a click anywhere in it sends no element text to usage
// analytics.
import React, { useCallback, useEffect, useRef, useState } from "react";
import { api, ApiError, ConnectionMovedError, NotAvailable, SigninMovedError, currentSignin, signinMovedSince, type AgentGeneration } from "../api";
import { agentKindWords, generationCauseWords, generationSubject, plainStart } from "../attribution";
import { ago } from "../util";
import { Attribution } from "./Attribution";
import { cx } from "./cx";
import { Fit } from "./Fit";

/** How many starts show before "Show more". */
export const STARTS_PAGE = 5;
/** The most pages read for one load: to find the first five, or one "Show more". */
export const MAX_PAGES = 3;
/** Waits between re-reads after the watched task changes; at most this many re-reads. */
export const REREAD_DELAYS_MS = [400, 1200, 3000];
/** One page asked, for a task and Project-wide alike: the daemon's default.
 *  A small page would hide the coordinator's starts behind a busy
 *  Project's workers, and a task's showable starts behind quiet ones. */
const PAGE_LIMIT = 200;

type Status = "loading" | "ok" | "error" | "unavailable";

/** The entries a list shows: the coordinator's own for settings, else
 *  all of the task's, plain starts included. Order is the daemon's:
 *  newest first. The lone-first-start quiet case is decided on the
 *  visible list, in `quietSingleStart`, not here. */
export function showableStarts(entries: AgentGeneration[], coordinatorOnly: boolean): AgentGeneration[] {
  return entries.filter((e) => !coordinatorOnly || e.kind === "coordinator");
}

/** The one quiet case: exactly one visible start, read to the end of
 *  the list (`exhausted`), a plain start, and a first start (cause
 *  `spawn`). While an older page may still hold more, `exhausted` is
 *  false and the list shows, so "nothing" is never said past the
 *  pages read. */
export function quietSingleStart(visible: AgentGeneration[], exhausted: boolean): boolean {
  return exhausted && visible.length === 1 && visible[0].cause === "spawn"
    && plainStart(visible[0].started_by, visible[0].accountable);
}

/** The newest entry of the wanted kind: the whole page for a task,
 *  only kind "coordinator" for settings. A re-read stops on this, not
 *  on the page's newest entry: a worker starting in the same seconds
 *  must not stop a coordinator's list before its own start is there. */
export function newestMatchingId(entries: AgentGeneration[], coordinatorOnly: boolean): string | null {
  return entries.find((e) => !coordinatorOnly || e.kind === "coordinator")?.id ?? null;
}

/** Whether another page could still add showable entries: the target
 *  is not met, pages remain in the budget and the last page was full. */
export function needsMorePages(showable: number, target: number, exhausted: boolean, pagesFetched: number): boolean {
  return showable < target && !exhausted && pagesFetched < MAX_PAGES;
}

const isSilent = (e: unknown) =>
  e instanceof NotAvailable || e instanceof SigninMovedError || e instanceof ConnectionMovedError
  || (e instanceof ApiError && (e.status === 404 || e.status === 501));

/** Re-read until the newest entry changes, at most the waits in
 *  `REREAD_DELAYS_MS`; returns how many re-reads were asked. `load`
 *  returns the newest entry's id after each read, or null when the
 *  list is empty. Stops early when `cancelled` turns true. */
export async function rereadForNewEntry(beforeId: string | null,
  load: () => Promise<string | null>,
  delays: readonly number[] = REREAD_DELAYS_MS,
  sleep: (ms: number) => Promise<void> = (ms) => new Promise((r) => setTimeout(r, ms)),
  cancelled?: () => boolean): Promise<number> {
  for (let i = 0; i < delays.length; i++) {
    await sleep(delays[i]);
    if (cancelled?.()) return i;
    const id = await load();
    if (cancelled?.()) return i + 1;
    if (id !== beforeId) return i + 1;
  }
  return delays.length;
}

/** One start. Names truncate with the full text on hover; no id is ever shown.
 *  A plain start (the person only declared, not known, or missing)
 *  shows only the head line: no Attribution, so no person, "This
 *  computer", or accountable wording appears. A person with a proof
 *  this version does not know is not plain: the row names them and
 *  says it is not known how they were confirmed. */
export function AgentStartRow({ entry }: { entry: AgentGeneration }) {
  const harness = [entry.harness, entry.model].filter((v): v is string => !!v?.trim());
  return (
    <li className="flex min-w-0 flex-col gap-1 border-b border-line py-2 last:border-b-0 last:pb-0" data-testid="agent-start">
      <div className="flex min-w-0 items-baseline gap-2">
        <span className="shrink-0 font-medium text-fg">{agentKindWords(entry.kind)}</span>
        <span className="shrink-0 text-dim">· {generationCauseWords(entry.cause)}</span>
        <span className="shrink-0 text-dim" title={entry.started_at}>{ago(entry.started_at)}</span>
        {harness.length > 0 && (
          <Fit className="min-w-0 font-mono text-dim" title={harness.join(" · ")}>
            {harness.join(" · ")}
          </Fit>
        )}
      </div>
      {!plainStart(entry.started_by, entry.accountable) && (
        <Attribution startedBy={entry.started_by} accountable={entry.accountable} subject={generationSubject(entry.kind)} />
      )}
    </li>
  );
}

type LoadResult = { ok: true } | { ok: false; silent: boolean; aborted: boolean };

export function AgentStarts({ projectId, taskId, coordinatorOnly = false, watchKey, title = "Starts", className, testid = "agent-starts" }: {
  projectId: string;
  /** The task's starts; absent lists the whole Project (coordinatorOnly picks its own out). */
  taskId?: string;
  coordinatorOnly?: boolean;
  /** The watched task's state and last change; a change re-reads the list, a little later. */
  watchKey?: string;
  title?: string;
  className?: string;
  testid?: string;
}) {
  const [entries, setEntries] = useState<AgentGeneration[]>([]);
  const [status, setStatus] = useState<Status>("loading");
  const [shown, setShown] = useState(STARTS_PAGE);
  const [exhausted, setExhausted] = useState(false);
  const [busyMore, setBusyMore] = useState(false);
  const [moreError, setMoreError] = useState(false);
  const live = useRef(true);
  const cursor = useRef<string | null>(null);
  const firstId = useRef<string | null>(null);
  const matchingId = useRef<string | null>(null);
  const prevWatch = useRef<string | undefined>(undefined);
  // Once a section has been shown for this task or Project, it stays
  // until the view changes: reaching the end must not make a list the
  // person can see vanish under their click.
  const everShown = useRef(false);
  const gen = useRef(0);
  const entriesRef = useRef(entries);
  entriesRef.current = entries;
  const shownRef = useRef(shown);
  shownRef.current = shown;
  const exhaustedRef = useRef(exhausted);
  exhaustedRef.current = exhausted;
  const pageLimit = PAGE_LIMIT;

  useEffect(() => { live.current = true; return () => { live.current = false; }; }, []);

  // One page; returns null when the answer belongs to a past sign-in or view.
  const fetchPage = useCallback(async (before: string | null): Promise<AgentGeneration[] | null> => {
    const asked = currentSignin();
    const page = await api.agentGenerations(projectId, { taskId, limit: pageLimit, ...(before ? { before } : {}) });
    if (signinMovedSince(asked) || !live.current) return null;
    return page;
  }, [projectId, taskId, pageLimit]);

  // The one loader: from the first page, or on from the cursor, until
  // `target` showable entries are held, the list ends or the page
  // budget runs out. A stale answer (sign-in, view or a newer load)
  // never lands; a failure keeps what is shown.
  const loadPages = useCallback(async (fromStart: boolean, target: number): Promise<LoadResult> => {
    const myGen = ++gen.current;
    const asked = currentSignin();
    const stale = () => signinMovedSince(asked) || !live.current || myGen !== gen.current;
    if (fromStart && !entriesRef.current.length) setStatus("loading");
    const held = fromStart ? [] : [...entriesRef.current];
    let before = fromStart ? null : cursor.current;
    let pages = 0;
    let done = fromStart ? false : exhaustedRef.current;
    try {
      while (needsMorePages(showableStarts(held, coordinatorOnly).length, target, done, pages)) {
        const page = await fetchPage(before);
        if (page === null || stale()) return { ok: false, silent: true, aborted: true };
        pages++;
        if (!page.length) { done = true; break; }
        held.push(...page);
        before = page[page.length - 1].id;
        if (page.length < pageLimit) done = true;
      }
      if (stale()) return { ok: false, silent: true, aborted: true };
      cursor.current = before;
      if (held.length) firstId.current = held[0].id;
      matchingId.current = newestMatchingId(held, coordinatorOnly);
      // A section is remembered as shown only when the answer that
      // lands actually shows one: a lone first plain start read to
      // the end stays quiet, and the former view's entries (still in
      // state for one render after a change) never count for the new one.
      const v = showableStarts(held, coordinatorOnly);
      if (v.length && !quietSingleStart(v, done)) everShown.current = true;
      setEntries(held);
      setExhausted(done);
      setStatus("ok");
      return { ok: true };
    } catch (e) {
      if (stale()) return { ok: false, silent: true, aborted: true };
      return { ok: false, silent: isSilent(e), aborted: false };
    }
  }, [fetchPage, coordinatorOnly, pageLimit]);

  const loadFromStart = useCallback(async (target: number) => {
    const r = await loadPages(true, target);
    if (!r.ok && !r.aborted && !entriesRef.current.length) {
      // Nothing was ever loaded: the error line stands in for the list.
      // With a good list, a failed re-read changes nothing.
      setStatus(r.silent ? "unavailable" : "error");
    }
  }, [loadPages]);

  useEffect(() => {
    cursor.current = null;
    firstId.current = null;
    matchingId.current = null;
    setEntries([]);
    setShown(STARTS_PAGE);
    setExhausted(false);
    setMoreError(false);
    everShown.current = false;
    prevWatch.current = watchKey;
    void loadFromStart(STARTS_PAGE);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [projectId, taskId, coordinatorOnly]);

  // The task's agent started or changed while this is on screen: the
  // new start may not be recorded yet, so re-read a little later,
  // at most three times with growing waits, and stop once it is there.
  useEffect(() => {
    if (watchKey === undefined || watchKey === prevWatch.current) return;
    prevWatch.current = watchKey;
    const beforeId = matchingId.current;
    let cancelled = false;
    void rereadForNewEntry(beforeId,
      async () => { await loadFromStart(Math.max(shownRef.current, STARTS_PAGE)); return matchingId.current; },
      REREAD_DELAYS_MS, undefined, () => cancelled);
    return () => { cancelled = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [watchKey]);

  const more = useCallback(async () => {
    // Already-loaded entries can still be hidden behind the button
    // when the list is exhausted, so only stop when nothing is held
    // back and no further page exists.
    if (busyMore) return;
    if (exhaustedRef.current && showableStarts(entriesRef.current, coordinatorOnly).length <= shownRef.current) return;
    setBusyMore(true);
    setMoreError(false);
    const target = shownRef.current + STARTS_PAGE;
    try {
      const r = await loadPages(false, target);
      if (!r.ok && !r.aborted) {
        // Keep the list; a 404/501 after a good list ends it, any
        // other failure leaves a quiet line under the list.
        if (r.silent) setExhausted(true);
        else setMoreError(true);
      }
      if (r.ok) setShown(target);
    } finally {
      if (live.current) setBusyMore(false);
    }
  }, [busyMore, loadPages, coordinatorOnly]);

  if (status === "unavailable" || status === "loading") return null;
  if (status === "error") {
    return (
      <div className={cx("flex min-w-0 items-baseline gap-2 font-sans text-s text-dim", className)} data-testid={testid}>
        <span>Couldn&rsquo;t load the starts.</span>
        <button type="button" className="btn small" onClick={() => void loadFromStart(STARTS_PAGE)}>Retry</button>
      </div>
    );
  }
  const visible = showableStarts(entries, coordinatorOnly);
  // A lone first plain start, read to the end, keeps the page quiet
  // only if it was never shown: once shown, it stays (see `everShown`).
  // With no visible start, show nothing once the list is read to the
  // end or nothing was read at all; while an older page may hold one,
  // the title with "Show more" stays instead.
  if (!everShown.current && quietSingleStart(visible, exhausted)) return null;
  if (!visible.length && (exhausted || !entries.length)) return null;
  const show = visible.slice(0, shown);
  const hasMore = visible.length > show.length || !exhausted;
  return (
    <section className={cx("min-w-0 font-sans text-s", className)} data-testid={testid} data-person-text="1" aria-label={title}>
      <h3 className="m-0 mb-1 text-s font-semibold text-fg">{title}</h3>
      {show.length > 0 && (
        <ul className="m-0 flex min-w-0 flex-col gap-0 p-0">
          {show.map((e) => <AgentStartRow key={e.id} entry={e} />)}
        </ul>
      )}
      {moreError && (
        <p className="m-0 mt-2 flex min-w-0 items-baseline gap-2 text-dim" role="status">
          <span>Couldn&rsquo;t load more starts.</span>
          <button type="button" className="btn small" onClick={() => void more()}>Retry</button>
        </p>
      )}
      {hasMore && !moreError && (
        <button type="button" className="btn small mt-2" disabled={busyMore} onClick={() => void more()}>
          Show more
        </button>
      )}
    </section>
  );
}
