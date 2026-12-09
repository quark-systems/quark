// An artifact's comment threads, in the margin beside it. Select words or pin an element, write,
// press Comment: Quark answers at once, editing that spot when the comment asks for a change, and
// the new version paints in place. Each card sits level with its spot and slides down when it
// would overlap the one above. You only ever press Comment, Reply, Resolve, Undo, Stop or Reopen.
// A thread is a side chat anchored to the quoted words (the side chat design): Quark's replies
// are CitedAnswers, states are StatePills, what happened is a trail of StepRows.
import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { api, type Artifact, type ArtifactComment, type CommentAnchor, type SideChatMessage } from "../../api";
import { putArtifactComment, useStore } from "../../store";
import { ago, errText } from "../../util";
import { anchorKind, isRunning, isThread, layoutMargin, threadPill } from "../../commentThreads";
import { BeadMarkdown, Button, CitedAnswer, Icon, StatePill, StepRow, TextArea, cx } from "../../ui";
import { sourceHref } from "../sidechat/anchors";

/** A comment being written: on these words or element, level with `top` in the margin. */
export interface Draft { anchor: CommentAnchor | null; top: number | null }

/** A thread's conversation (its side chat), kept current by its events. */
function useThreadMessages(c: ArtifactComment): SideChatMessage[] | null {
  const activity = useStore((s) => (c.chat_id ? s.sideChatActivity[c.chat_id] ?? 0 : 0));
  const [messages, setMessages] = useState<SideChatMessage[] | null>(null);
  useEffect(() => {
    if (!c.chat_id) return;
    let live = true;
    api.sideChat(c.chat_id).then((d) => { if (live) setMessages(d.messages); }, () => undefined);
    return () => { live = false; };
  }, [c.chat_id, activity, c.state, c.edit_version]);
  return messages;
}

export function CommentMargin({ artifact: a, version, threads, numbers, tops, positioned, draft, onDraftDone, selected, onSelect, testid = "comment-margin" }: {
  artifact: Artifact;
  /** The version on screen: new comments are on it. */
  version: number;
  threads: ArtifactComment[];
  numbers: Map<string, number>;
  /** Each thread's spot, in the margin's coordinates; null when its words are gone. */
  tops: Map<string, number | null>;
  /** Cards sit level with their spots (beside the artifact) or stack (a narrow panel). */
  positioned: boolean;
  draft: Draft | null;
  onDraftDone: () => void;
  selected: string | null;
  onSelect: (id: string | null) => void;
  testid?: string;
}) {
  const [showResolved, setShowResolved] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const open = threads.filter((c) => c.state !== "resolved");
  const resolved = threads.filter((c) => c.state === "resolved");
  const done = open.filter((c) => c.state === "done");
  const heights = useRef(new Map<string, number>());
  const [, remeasured] = useState(0);
  const measure = useCallback((id: string) => (el: HTMLElement | null) => {
    if (!el) return;
    const h = el.offsetHeight;
    if (heights.current.get(id) !== h) { heights.current.set(id, h); remeasured((n) => n + 1); }
  }, []);

  const placed = useMemo(() => {
    if (!positioned) return new Map<string, number>();
    const items = open.map((c) => ({ id: c.id, want: tops.get(c.id) ?? null, height: heights.current.get(c.id) ?? 96 }));
    if (draft) items.push({ id: "draft", want: draft.top, height: heights.current.get("draft") ?? 150 });
    return layoutMargin(items);
  }, [positioned, open, tops, draft, heights.current.size, remeasured]); // eslint-disable-line react-hooks/exhaustive-deps
  const bottom = Math.max(0, ...[...placed.entries()].map(([id, t]) => t + (heights.current.get(id) ?? 96)));

  const resolveAllDone = async () => {
    setErr(null);
    try { for (const c of done) putArtifactComment(await api.resolveComment(a.project_id, a.id, c.id)); }
    catch (e) { setErr(errText(e)); }
  };

  const at = (id: string): React.CSSProperties | undefined => positioned ? { position: "absolute", top: placed.get(id) ?? 0, left: 0, right: 0 } : undefined;

  return (
    <aside className={cx("comment-margin", positioned && "positioned")} aria-label="Comment threads" data-testid={testid}>
      <div className="comment-margin-head">
        <span data-testid="threads-open-count">Open {open.length}</span>
        <span className="faint">Resolved {resolved.length}</span>
        <span className="spacer" />
        {done.length > 1 && <Button kind="quiet" onClick={() => void resolveAllDone()} data-testid="threads-resolve-done">Resolve all done</Button>}
      </div>
      {err && <p className="comment-margin-error" role="alert">{err}</p>}
      <div className="comment-margin-cards" style={positioned ? { position: "relative", minHeight: bottom + 16 } : undefined}>
        {draft && (
          <div ref={measure("draft")} style={at("draft")}>
            <NewThread artifact={a} version={version} draft={draft} onDone={onDraftDone} />
          </div>
        )}
        {open.map((c) => (
          <div key={c.id} ref={measure(c.id)} style={at(c.id)}>
            <ThreadCard artifact={a} c={c} n={numbers.get(c.id) ?? 0} outdated={!!c.anchor?.quote && tops.get(c.id) === null}
              selected={selected === c.id} onSelect={() => onSelect(selected === c.id ? null : c.id)} />
          </div>
        ))}
        {!open.length && !draft && (
          <p className="comment-margin-empty" data-testid="threads-empty">
            Select words or press Comment and pick an element. Quark answers each comment at once and makes the change in place.
          </p>
        )}
      </div>
      {resolved.length > 0 && (
        <div className="comment-margin-resolved" data-testid="threads-resolved">
          <button type="button" className="comment-margin-fold" onClick={() => setShowResolved(!showResolved)} aria-expanded={showResolved}>
            <Icon name={showResolved ? "chevron-down" : "chevron-right"} size={12} />
            {resolved.length} resolved {resolved.length === 1 ? "thread" : "threads"} folded · {showResolved ? "Hide" : "Show"}
          </button>
          {showResolved && resolved.map((c) => <ResolvedRow key={c.id} artifact={a} c={c} n={numbers.get(c.id) ?? 0} />)}
        </div>
      )}
    </aside>
  );
}

/** The quoted words or element a thread is on, one or two lines. */
function Quote({ anchor, onClear }: { anchor: CommentAnchor; onClear?: () => void }) {
  return (
    <blockquote className="artifact-comment-quote" data-testid="thread-quote">
      <span className="comment-quote-text">{anchor.element && <b>Element · </b>}{anchor.quote}</span>
      {onClear && <button type="button" aria-label="Comment on the whole artifact instead" title="Comment on the whole artifact instead" onClick={onClear}><Icon name="close" size={12} /></button>}
    </blockquote>
  );
}

/** A new comment: one button, no recipient to choose. */
function NewThread({ artifact: a, version, draft, onDone }: { artifact: Artifact; version: number; draft: Draft; onDone: () => void }) {
  const [text, setText] = useState("");
  const [anchor, setAnchor] = useState<CommentAnchor | null>(draft.anchor);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const box = useRef<HTMLTextAreaElement>(null);
  useEffect(() => { setAnchor(draft.anchor); }, [draft.anchor]);
  useLayoutEffect(() => { box.current?.focus(); }, []);
  const send = async () => {
    if (!text.trim() || busy) return;
    setBusy(true); setErr(null);
    try {
      putArtifactComment(await api.addArtifactComment(a.project_id, a.id, { body: text.trim(), version, anchor, thread: true }));
      setText("");
      onDone();
    } catch (e) { setErr(errText(e)); } finally { setBusy(false); }
  };
  return (
    <div className="comment-card new" data-testid="thread-new">
      {anchor ? <Quote anchor={anchor} onClear={() => setAnchor(null)} /> : <p className="comment-card-whole">On the whole artifact</p>}
      <TextArea ref={box} aria-label="Comment" placeholder={anchor ? "What should change here?" : "What should change?"} rows={3} value={text}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => { if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) { e.preventDefault(); void send(); } if (e.key === "Escape") onDone(); }} />
      {err && <p className="comment-margin-error" role="alert">{err}</p>}
      <div className="comment-card-actions">
        <span className="spacer" />
        <Button kind="quiet" onClick={onDone}>Cancel</Button>
        <Button kind="primary" disabled={!text.trim() || busy} onClick={() => void send()} data-testid="thread-comment">Comment</Button>
      </div>
    </div>
  );
}

function ThreadCard({ artifact: a, c, n, outdated, selected, onSelect }: {
  artifact: Artifact; c: ArtifactComment; n: number; outdated: boolean; selected: boolean; onSelect: () => void;
}) {
  const messages = useThreadMessages(c);
  const [replying, setReplying] = useState(false);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const pill = threadPill(c);
  const thread = isThread(c);
  const running = isRunning(c);

  const act = async (f: () => Promise<ArtifactComment>) => {
    setBusy(true); setErr(null);
    try { putArtifactComment(await f()); return true; } catch (e) { setErr(errText(e)); return false; } finally { setBusy(false); }
  };
  const reply = async () => {
    const t = text.trim();
    if (!t) return;
    if (await act(() => api.replyToComment(a.project_id, a.id, c.id, t))) { setText(""); setReplying(false); }
  };

  // The conversation: everything when the thread is picked, else the comment and the latest answer.
  const shown = useMemo(() => {
    if (!messages) return null;
    if (selected) return messages;
    const firstUser = messages.find((m) => m.role === "user");
    const last = [...messages].reverse().find((m) => m.role === "assistant");
    return [firstUser, last].filter((m): m is SideChatMessage => !!m);
  }, [messages, selected]);

  return (
    <article className={cx("comment-card", selected && "selected", running && "running")} data-testid="thread" data-state={c.state} data-n={n}
      onClick={(e) => { if (!(e.target as HTMLElement).closest("button, textarea, a")) onSelect(); }}>
      <header className="comment-card-head">
        <span className="comment-pin" aria-label={`Thread ${n}`}>{n}</span>
        <span className="comment-card-kind">{anchorKind(c.anchor)}{outdated ? " · outdated" : ""}{c.version !== a.current_version && c.state !== "working" ? ` · v${c.version}` : ""}</span>
        <span className="spacer" />
        <StatePill state={pill.state} label={pill.label} testid="thread-state" />
      </header>
      {selected && c.anchor?.quote && <Quote anchor={c.anchor} />}
      <div className="comment-card-log">
        {!thread && <Said who="You" text={c.body} />}
        {thread && !shown && <Said who="You" text={c.body} />}
        {shown?.map((m) => <Message key={m.id} m={m} pid={a.project_id} />)}
        {!thread && c.state === "resolved" && c.resolve_note && <p className="comment-card-note">{c.resolve_note}</p>}
      </div>
      {running && (
        <div className="comment-card-running" data-testid="thread-running">
          <span>{c.state === "queued" ? "Waits for another thread rewriting this spot." : "Working on it…"}</span>
          <Button kind="quiet" disabled={busy} onClick={() => void act(() => api.stopComment(a.project_id, a.id, c.id))} data-testid="thread-stop">Stop</Button>
        </div>
      )}
      {c.state === "failed" && c.error && <p className="comment-margin-error" role="alert">{c.error}</p>}
      {err && <p className="comment-margin-error" role="alert">{err}</p>}
      {replying ? (
        <div className="comment-card-reply">
          <TextArea aria-label="Reply" rows={2} autoFocus value={text} placeholder={c.state === "failed" ? "Reply to try again" : "Reply"}
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => { if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) { e.preventDefault(); void reply(); } if (e.key === "Escape") setReplying(false); }} />
          <div className="comment-card-actions">
            <span className="spacer" />
            <Button kind="quiet" onClick={() => setReplying(false)}>Cancel</Button>
            <Button kind="primary" disabled={!text.trim() || busy} onClick={() => void reply()} data-testid="thread-send-reply">Reply</Button>
          </div>
        </div>
      ) : !running && (
        <div className="comment-card-actions">
          <Button kind="quiet" disabled={busy} onClick={() => void act(() => api.resolveComment(a.project_id, a.id, c.id))} data-testid="thread-resolve">Resolve</Button>
          {thread && c.state === "done" && !!c.edit_version && !!c.edits?.length &&
            <Button kind="quiet" disabled={busy} onClick={() => void act(() => api.undoComment(a.project_id, a.id, c.id))} data-testid="thread-undo">Undo</Button>}
          {thread && <Button kind="quiet" disabled={busy} onClick={() => setReplying(true)} data-testid="thread-reply">Reply</Button>}
        </div>
      )}
    </article>
  );
}

function Said({ who, text }: { who: string; text: string }) {
  return <div className="comment-said"><span className="comment-who">{who}</span><p>{text}</p></div>;
}

function Message({ m, pid }: { m: SideChatMessage; pid: string }) {
  if (m.role === "user") return <Said who="You" text={m.text} />;
  if (m.role === "status") return <ol className="comment-card-trail"><StepRow state={/^stopped/i.test(m.text) ? "idle" : /^could not/i.test(m.text) ? "needs" : "done"} title={m.text} when={ago(m.created_at)} /></ol>;
  return (
    <CitedAnswer author="Quark" sources={m.sources.map((s) => ({ title: s.title, meta: s.meta, href: sourceHref(pid, s) }))} testid="thread-answer">
      <BeadMarkdown text={m.text} project={pid} cites={m.sources.length} />
    </CitedAnswer>
  );
}

/** A resolved thread, folded to one line. Reopen brings it back; a reply would too. */
function ResolvedRow({ artifact: a, c, n }: { artifact: Artifact; c: ArtifactComment; n: number }) {
  const [busy, setBusy] = useState(false);
  const reopen = async () => {
    setBusy(true);
    try { putArtifactComment(await api.reopenComment(a.project_id, a.id, c.id)); } finally { setBusy(false); }
  };
  return (
    <div className="comment-resolved-row" data-testid="thread-resolved">
      <span className="comment-pin done" aria-label={`Thread ${n}`}>{n}</span>
      <span className="ellipsis" title={c.body}>{c.body}</span>
      {c.edit_version ? <span className="faint">kept in v{c.edit_version}</span> : null}
      <Button kind="quiet" disabled={busy} onClick={() => void reopen()} data-testid="thread-reopen">Reopen</Button>
    </div>
  );
}
