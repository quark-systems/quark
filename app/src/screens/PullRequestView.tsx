// One pull request: its description and conversation (quark-atn), the diff with line comments
// for the owning worker, and the verification evidence (ADR-15), on the left; gates, checks, reviews and the Project's standing approval on
// the right; approve and merge in the header.
import React, { useEffect, useMemo, useRef, useState } from "react";
import { api, ApiError, Evidence, NotAvailable, PullRequest } from "../api";
import { go, href } from "../nav";
import { externalLink } from "../links";
import { closePullRequest, mergePullRequest, refreshPullRequest, removePullRequest, useStore } from "../store";
import { ago, errText } from "../util";
import { DiffFile, parseUnifiedDiff } from "../components/diff/model";
import { DiffFocus, LineComment, OnComment } from "../components/diff/DiffView";
import { ChangedFiles } from "../components/diff/ChangedFiles";
import { DiffTarget, PrConversation } from "../components/PrConversation";
import { FileSource } from "../components/diff/ImageDiff";
import { StandingApproval } from "../components/StandingApproval";
import { MergeWaitNote } from "../components/MergeWait";
import { RoundsPanel } from "../components/Rounds";
import { EvidencePanel, EvidenceSummary } from "../components/Evidence";
import { Unavailable } from "../components/Unavailable";
import { useAutoGrow } from "../components/Composer";
import { closedBelow, evidenceOutcome, checkOutcome, checksMeta, mergeBlocker, prStateMeta, prTitle, reviewLabel, reviewMeta, sortChecks, stackedOn } from "../prs";
import { useDraft } from "../drafts";
import { ProjectLabel } from "../ui";
import { Discuss } from "../components/sidechat/ChatsPanel";
import { WaitingForQuark } from "../ui/QuarkLoader";
import { onCluster } from "../cloud";

/** One PR; given a project it sits in that project's Pull requests tab and leads back to it. */
export function PullRequestView({ id, project: scope }: { id: string; project?: string }) {
  const pr = useStore((s) => s.pullRequests[id]);
  const project = useStore((s) => (pr ? s.projects[pr.project_id] : undefined));
  const activity = useStore((s) => s.prActivity[id] ?? 0);
  const connected = useStore((s) => s.connected);
  const [status, setStatus] = useState<"loading" | "ok" | "missing" | "unavailable" | "error">(pr ? "ok" : "loading");
  const [err, setErr] = useState<string | null>(null);
  const [comments, setComments] = useState<LineComment[]>([]);
  const [tab, setTab] = useState<"overview" | "diff" | "evidence">("overview");
  const [focus, setFocus] = useState<DiffFocus | null>(null);
  const mergeNote = useStore((s) => s.merges[id]?.note ?? null);
  const openLine = (t: DiffTarget) => {
    setFocus((f) => ({ ...t, n: (f?.n ?? 0) + 1 }));
    setTab("diff");
  };

  // Refetch on open and whenever a check, review or partial PR event names this PR.
  useEffect(() => {
    refreshPullRequest(id).then(() => setStatus("ok")).catch((e) => {
      if (e instanceof NotAvailable) setStatus("unavailable");
      else if (e instanceof ApiError && e.status === 404) setStatus("missing");
      else { setStatus((s) => (s === "ok" ? s : "error")); setErr(errText(e)); }
    });
  }, [id, activity, connected]);

  const comment = (c: { text: string; path?: string; line?: number; side?: "new" | "old" }) =>
    api.commentPullRequest(id, c).catch((e) => {
      throw e instanceof NotAvailable ? new Error("Commenting is not available from this daemon yet") : e;
    });
  const onComment: OnComment = async ({ body, ...at }) => {
    await comment({ text: body, ...at });
    setComments((cs) => [...cs, { body, ...at }]);
  };

  if (!pr) {
    if (status === "unavailable") return <div className="screen scroll"><Unavailable what="The PR center" endpoint={`GET /v1/pull-requests/${id}`} /></div>;
    return (
      <div className="empty">
        {status === "missing" ? "This pull request does not exist on the daemon." : status === "error" ? err : connected ? "Loading…" : <WaitingForQuark cluster={onCluster()} />}
      </div>
    );
  }
  const st = prStateMeta[pr.state];

  return (
    <>
      <div className="header">
        <a className="crumb" href={href(scope ? { name: "pulls", project: scope } : { name: "prs" })}>Pull requests</a>
        <span className="faint">/</span>
        <h1 className="ellipsis" title={prTitle(pr)}>{prTitle(pr)}</h1>
        <span className={"pill " + st.cls} data-testid="pr-state">{st.label}</span>
        <a className="pill mono shrink" title={`${pr.repo}#${pr.number}`} {...externalLink(pr.url)} data-testid="pr-forge-link">{pr.repo}#{pr.number}</a>
        <span className="spacer" />
        <Discuss pid={pr.project_id} anchor={{ kind: "pull-request", id: pr.id, title: prTitle(pr) }} />
        <PrActions pr={pr} />
      </div>
      <div className="state-note">
        <span className="mono">{pr.head_ref ?? "?"} → {pr.base_ref ?? "?"}</span>
        <StackedNote pr={pr} />
        {pr.author && <> · by {pr.author}</>}
        {project && <> · <ProjectLabel project={project.id} link size="sm" /></>}
        {pr.task_id && <> · <a href={href({ name: "task", id: pr.task_id })}>worker</a></>}
        {pr.updated_at && <span className="faint"> · updated {ago(pr.updated_at)}</span>}
        {" · "}<RemovePr pr={pr} onRemoved={() => go(scope ? { name: "pulls", project: scope } : { name: "prs" })} />
      </div>
      {mergeNote && !(mergeNote.ok && pr.state === "merged") && (
        <div className={"state-note " + (mergeNote.ok ? "ok" : "bad")} role={mergeNote.ok ? "status" : "alert"} data-testid="merge-result">{mergeNote.text}</div>
      )}
      {pr.missing ? <div className="state-note bad" data-testid="pr-missing">{pr.repo} has no pull request #{pr.number}. It holds no worker up; remove it if it was only mentioned.</div>
        : pr.sync_error && <div className="state-note bad">Could not read the forge{pr.synced_at ? ` (last read ${ago(pr.synced_at)})` : ""}: {pr.sync_error}</div>}
      <MergeWaitNote pr={pr} />
      <div className="screen pr-detail">
        <section className="pr-diff">
          <div className="tabs" role="tablist">
            <button role="tab" aria-selected={tab === "overview"} className={tab === "overview" ? "on" : ""} onClick={() => setTab("overview")}>Overview</button>
            <button role="tab" aria-selected={tab === "diff"} className={tab === "diff" ? "on" : ""} onClick={() => setTab("diff")}>Diff</button>
            <button role="tab" aria-selected={tab === "evidence"} className={tab === "evidence" ? "on" : ""} onClick={() => setTab("evidence")}
              data-testid="tab-evidence">
              Evidence{pr.evidence && <EvidenceBadge ev={pr.evidence} />}
            </button>
          </div>
          {/* All stay mounted so the diff, its scroll and open comment boxes survive a tab switch. */}
          <div className="tab-body" hidden={tab !== "overview"}>
            <PrConversation pr={pr} onOpenLine={openLine} />
          </div>
          <div className="tab-body" hidden={tab !== "diff"}>
            <DiffPanel pr={pr} comments={comments} focus={focus}
              onComment={pr.state === "merged" || pr.state === "closed" ? undefined : onComment} />
            {pr.state !== "merged" && pr.state !== "closed" && <PrCommentBox prId={pr.id} onSend={(text) => comment({ text })} />}
          </div>
          <div className="tab-body" hidden={tab !== "evidence"}>
            <EvidencePanel prId={pr.id} ev={pr.evidence} />
          </div>
        </section>
        <aside className="pr-info">
          <RoundsPanel pr={pr} />
          <div className="panel-head">Verification gates</div>
          <EvidenceSummary ev={pr.evidence} onOpen={() => setTab("evidence")} />
          <ChecksPanel pr={pr} />
          <ReviewsPanel pr={pr} />
          {project && (
            <>
              <div className="panel-head">Standing approval</div>
              <div className="side-pad"><StandingApproval project={project} /></div>
            </>
          )}
        </aside>
      </div>
    </>
  );
}

function EvidenceBadge({ ev }: { ev: Evidence }) {
  const o = evidenceOutcome(ev.state);
  return <span className={"pr-glyph " + o.cls} title={ev.stale ? "For an older commit" : o.label}>{ev.stale ? "!" : o.glyph}</span>;
}

// ---- merge ----

/** The PR below this one that was closed without merging, leaving its base abandoned. */
function useClosedBelow(pr: PullRequest): PullRequest | null {
  const all = useStore((s) => s.pullRequests);
  return useMemo(() => closedBelow(pr, Object.values(all)), [pr, all]);
}

/** The open PR this one is stacked on, from the PRs the daemon tracks. */
function useStackedOn(pr: PullRequest): PullRequest | null {
  const all = useStore((s) => s.pullRequests);
  return useMemo(() => stackedOn(pr, Object.values(all)), [pr, all]);
}

function StackedNote({ pr }: { pr: PullRequest }) {
  const below = useStackedOn(pr);
  if (!below) return null;
  return <> · stacked on <a href={href({ name: "pulls", project: below.project_id, id: below.id })} data-testid="pr-stacked-on">#{below.number}</a></>;
}

/** Takes a stray PR, one a worker only mentioned or that does not exist, out of Quark in two clicks. */
function RemovePr({ pr, onRemoved }: { pr: PullRequest; onRemoved: () => void }) {
  const busy = useStore((s) => s.merges[pr.id]?.busy ?? false);
  const [confirming, setConfirming] = useState(false);
  useEffect(() => {
    if (!confirming) return;
    const t = setTimeout(() => setConfirming(false), 4000);
    return () => clearTimeout(t);
  }, [confirming]);
  const remove = () => { setConfirming(false); void removePullRequest(pr.id).then((gone) => { if (gone) onRemoved(); }); };
  const look = "cursor-pointer border-0 bg-transparent p-0 font-sans text-[12px] underline underline-offset-2 disabled:cursor-default ";
  return confirming ? (
    <button type="button" className={look + "text-red"} onClick={remove} disabled={busy} data-testid="confirm-remove">Remove from Quark?</button>
  ) : (
    <button type="button" className={look + "text-dim hover:text-fg"} onClick={() => setConfirming(true)} disabled={busy} data-testid="remove-pr"
      title="Take this PR out of Quark and off its worker, for one that was only mentioned. Nothing changes on the forge.">Remove</button>
  );
}

/** The merge and close buttons. Their result shows under the header, where a long refusal has room. */
function PrActions({ pr }: { pr: PullRequest }) {
  const busy = useStore((s) => s.merges[pr.id]?.busy ?? false);
  const [confirming, setConfirming] = useState(false);
  const [closing, setClosing] = useState(false);
  const blocker = mergeBlocker(pr, useStackedOn(pr), useClosedBelow(pr));

  useEffect(() => {
    if (!confirming && !closing) return;
    const t = setTimeout(() => { setConfirming(false); setClosing(false); }, 4000);
    return () => clearTimeout(t);
  }, [confirming, closing]);

  const merge = () => { setConfirming(false); void mergePullRequest(pr.id); };
  const close = () => { setClosing(false); void closePullRequest(pr.id); };

  if (pr.state === "merged") return <div className="controls"><span className="pill accent">merged {ago(pr.merged_at)}</span></div>;
  if (pr.state === "closed") return <div className="controls">{!pr.missing && <span className="pill">closed {ago(pr.closed_at)}</span>}</div>;
  return (
    <div className="controls">
      {blocker && <span className="faint small-text ellipsis" data-testid="merge-blocker" title={blocker.reason}>{blocker.reason}</span>}
      {closing ? (
        <button className="btn danger" onClick={close} disabled={busy} data-testid="confirm-close">Close without merging</button>
      ) : (
        <button className="btn" disabled={busy} data-testid="close-pr" title="Close this pull request without merging it"
          onClick={() => setClosing(true)}>Close</button>
      )}
      {confirming ? (
        <button className="btn danger" onClick={merge} data-testid="confirm-merge">Merge anyway</button>
      ) : (
        <button className={"btn" + (blocker ? "" : " on")} disabled={busy || !!blocker?.hard} data-testid="merge"
          title="Approve and merge through the engine's guarded merge"
          onClick={() => (blocker ? setConfirming(true) : merge())}>
          {busy ? "Merging…" : "Approve and merge"}
        </button>
      )}
    </div>
  );
}

// ---- diff ----

function DiffPanel({ pr, comments, onComment, focus }: {
  pr: PullRequest; comments: LineComment[]; onComment?: OnComment; focus?: DiffFocus | null;
}) {
  const [files, setFiles] = useState<DiffFile[] | null>(null);
  const [truncated, setTruncated] = useState(false);
  const [status, setStatus] = useState<"loading" | "ok" | "unavailable" | "error">("loading");
  const [err, setErr] = useState<string | null>(null);
  const [conflicts, setConflicts] = useState<{ files: ReadonlySet<string>; unknown: string | null } | null>(null);

  const source = useMemo<FileSource>(() => ({
    url: (path, side) => api.pullRequestFileUrl(pr.id, path, side),
    // GitHub shows the head version at its commit; the base one is on the PR's files page.
    external: (path, side) => pr.provider !== "github" ? null
      : side === "head" && pr.head_sha ? `https://github.com/${pr.repo}/blob/${pr.head_sha}/${path.split("/").map(encodeURIComponent).join("/")}`
      : `${pr.url}/files`,
  }), [pr.id, pr.provider, pr.repo, pr.head_sha, pr.url]);

  // The diff only changes with the head commit.
  useEffect(() => {
    let live = true;
    api.pullRequestDiff(pr.id)
      .then((d) => { if (live) { setFiles(parseUnifiedDiff(d.patch)); setTruncated(d.truncated); setStatus("ok"); } })
      .catch((e) => {
        if (!live) return;
        if (e instanceof NotAvailable) setStatus("unavailable");
        else { setStatus("error"); setErr(errText(e)); }
      });
    return () => { live = false; };
  }, [pr.id, pr.head_sha, pr.state]);

  // Which files conflict, when the forge says the PR does; a daemon without the endpoint marks none.
  useEffect(() => {
    if (pr.mergeable !== "conflicting") { setConflicts(null); return; }
    let live = true;
    api.pullRequestConflicts(pr.id)
      .then((c) => { if (live) setConflicts({ files: new Set(c.files), unknown: c.files.length ? null : c.unknown_reason ?? null }); })
      .catch(() => { if (live) setConflicts(null); });
    return () => { live = false; };
  }, [pr.id, pr.head_sha, pr.mergeable]);

  if (status === "unavailable") return <Unavailable what="The PR diff" endpoint={`GET /v1/pull-requests/${pr.id}/diff`} />;
  if (files && files.length > 0) return (
    <div className="pr-files" data-testid="pr-diff">
      <ChangedFiles files={files} viewedKey={pr.id} conflicts={conflicts?.files} comments={comments} onComment={onComment} focus={focus} source={source}>
        {truncated && <div className="state-note">This diff was cut at the daemon's size limit.</div>}
        {conflicts && conflicts.files.size > 0 && (
          <div className="state-note bad" data-testid="pr-conflicts">
            Conflicts with {pr.base_ref ?? "the base branch"} in {conflicts.files.size === 1 ? "1 file" : `${conflicts.files.size} files`}, marked in the file tree.
          </div>
        )}
        {conflicts?.unknown && <div className="state-note" data-testid="pr-conflicts">Conflicts with {pr.base_ref ?? "the base branch"}; could not tell which files: {conflicts.unknown}.</div>}
        {onComment && <div className="faint small-text diff-hint">Click a line number to comment for the worker.</div>}
      </ChangedFiles>
    </div>
  );
  return (
    <div className="diff-body" data-testid="pr-diff">
      {status === "error" && <div className="form-error">{err}</div>}
      {status === "loading" && <div className="empty">Loading the diff…</div>}
      {truncated && <div className="state-note">This diff was cut at the daemon's size limit.</div>}
      {files && !files.length && <div className="empty">No textual changes.</div>}
    </div>
  );
}

function PrCommentBox({ prId, onSend }: { prId: string; onSend: (body: string) => Promise<void> }) {
  const [text, setText] = useDraft(`pr-comment:${prId}`);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<{ ok: boolean; text: string } | null>(null);
  const box = useRef<HTMLTextAreaElement>(null);
  useAutoGrow(box, text);
  const send = async () => {
    const t = text.trim();
    if (!t || busy) return;
    setBusy(true); setNote(null);
    try { await onSend(t); setText(""); setNote({ ok: true, text: "Sent to the worker" }); }
    catch (e) { setNote({ ok: false, text: errText(e) }); }
    finally { setBusy(false); }
  };
  return (
    <div className="composer steer">
      <textarea ref={box} rows={1} value={text} aria-label="Comment on the pull request"
        placeholder="Comment on the whole PR for the worker (Enter to send, Shift+Enter for a newline)"
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) { e.preventDefault(); void send(); }
        }} />
      <div className="steer-side">
        <button className="btn" onClick={() => void send()} disabled={busy || !text.trim()}>{busy ? "Sending…" : "Comment"}</button>
        {note && <span className={(note.ok ? "ok" : "bad") + " small-text"} role="status">{note.text}</span>}
      </div>
    </div>
  );
}

// ---- checks and reviews ----

function ChecksPanel({ pr }: { pr: PullRequest }) {
  const sorted = useMemo(() => sortChecks(pr.checks), [pr.checks]);
  const m = checksMeta[pr.checks_state];
  return (
    <>
      <div className="panel-head">Checks <span className={"pill " + m.cls}>{m.label}</span></div>
      <div className="check-list" data-testid="pr-checks">
        {sorted.map((c) => {
          const o = checkOutcome(c);
          return (
            <div className="check-row" key={c.name}>
              <span className={"pr-glyph " + o.cls}>{o.glyph}</span>
              {c.details_url ? <a className="ellipsis" href={c.details_url} target="_blank" rel="noreferrer">{c.name}</a> : <span className="ellipsis">{c.name}</span>}
              <span className={"faint small-text " + o.cls}>{o.label}</span>
            </div>
          );
        })}
        {!sorted.length && <div className="side-note faint">No checks reported.</div>}
      </div>
    </>
  );
}

function ReviewsPanel({ pr }: { pr: PullRequest }) {
  const m = reviewMeta[pr.review_decision];
  const sorted = useMemo(() => [...pr.reviews].sort((a, b) => (b.submitted_at ?? "").localeCompare(a.submitted_at ?? "")), [pr.reviews]);
  return (
    <>
      <div className="panel-head">Reviews <span className={"pill " + m.cls}>{m.label}</span></div>
      <div className="review-list" data-testid="pr-reviews">
        {sorted.map((r) => {
          const l = reviewLabel[r.state];
          return (
            <div className="review" key={r.id}>
              <div><b>{r.author ?? "someone"}</b> <span className={l.cls}>{l.label}</span> <span className="faint small-text">{ago(r.submitted_at)}</span></div>
              {r.body && <div className="review-body">{r.body}</div>}
            </div>
          );
        })}
        {!sorted.length && <div className="side-note faint">No reviews yet.</div>}
      </div>
    </>
  );
}
