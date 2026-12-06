// An artifact's comments: write one on the version you are reading (on the words you selected, or
// on the whole thing), send it to the coordinator or to the worker that made the artifact, and see
// it resolved with the agent's note.
import React, { useEffect, useMemo, useState } from "react";
import { api, type Artifact, type ArtifactComment, type CommentAnchor } from "../../api";
import { href } from "../../nav";
import { loadArtifactComments, putArtifactComment, useStore } from "../../store";
import { ago, errText, isActive } from "../../util";
import { anchorFor, commentMessage, makerOf, orderComments } from "../../artifacts";
import { useLabels } from "../../persona";
import { Button, Icon, TextArea } from "../../ui";

/** The words selected inside `root`, as an anchor in the text around them. */
export function selectionAnchor(root: HTMLElement | null): CommentAnchor | null {
  const sel = typeof window !== "undefined" ? window.getSelection() : null;
  if (!root || !sel || sel.isCollapsed || !sel.anchorNode || !root.contains(sel.anchorNode)) return null;
  return anchorFor(root.innerText || root.textContent || "", sel.toString());
}

export function ArtifactComments({ artifact: a, version, bodyRef, quote, onQuoteUsed }: {
  artifact: Artifact;
  /** The version on screen: new comments are on it. */
  version: number;
  bodyRef: React.RefObject<HTMLElement | null>;
  /** Words picked with "Comment on selection" before the panel opened. */
  quote: CommentAnchor | null;
  onQuoteUsed: () => void;
}) {
  const pid = a.project_id;
  const loaded = useStore((s) => s.artifactComments[a.id]);
  const tasks = useStore((s) => s.tasks);
  const l = useLabels(pid);
  const [text, setText] = useState("");
  const [anchor, setAnchor] = useState<CommentAnchor | null>(quote);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  useEffect(() => { loadArtifactComments(pid, a.id).catch((e) => setError(errText(e))); }, [pid, a.id]);
  useEffect(() => { if (quote) { setAnchor(quote); onQuoteUsed(); } }, [quote]); // eslint-disable-line react-hooks/exhaustive-deps

  const list = useMemo(() => orderComments(loaded ?? []), [loaded]);
  const worker = a.task_id ? tasks[a.task_id] : undefined;
  const workerLive = !!worker && isActive(worker.state);
  const coordinator = l.role("coordinator");
  const link = href({ name: "artifact", project: pid, slug: a.slug });

  const run = async (key: string, f: () => Promise<ArtifactComment | void>) => {
    setBusy(key); setError(null);
    try {
      const c = await f();
      if (c) putArtifactComment(c);
    } catch (e) { setError(errText(e)); } finally { setBusy(null); }
  };
  const add = (send?: "coordinator" | "worker") => run("add", async () => {
    const c = await api.addArtifactComment(pid, a.id, { body: text.trim(), version, anchor });
    putArtifactComment(c);
    setText(""); setAnchor(null);
    if (send) return deliver(c, send);
    return c;
  });
  // The message goes by the usual paths (the coordinator's chat, a worker's steer), then the comment records it.
  const deliver = async (c: ArtifactComment, to: "coordinator" | "worker") => {
    const msg = commentMessage(a, c, link);
    if (to === "coordinator") await api.sendChat(pid, msg);
    else await api.steer(a.task_id!, msg);
    return api.markCommentSent(pid, a.id, c.id, to === "coordinator" ? "coordinator" : `task:${a.task_id}`);
  };

  const quoteFromSelection = () => {
    const got = selectionAnchor(bodyRef.current);
    if (got) setAnchor(got);
  };

  return (
    <section className="artifact-comments" aria-label="Comments" data-testid="artifact-comments">
      <div className="artifact-comment-new">
        {anchor && (
          <blockquote className="artifact-comment-quote" data-testid="artifact-comment-anchor">
            <span>{anchor.quote}</span>
            <button type="button" aria-label="Comment on the whole artifact instead" title="Comment on the whole artifact instead" onClick={() => setAnchor(null)}><Icon name="close" size={12} /></button>
          </blockquote>
        )}
        <TextArea aria-label="Comment" placeholder={anchor ? "Comment on the quoted words" : "Comment on this version (select words first to quote them)"}
          value={text} onChange={(e) => setText(e.target.value)} rows={3} />
        <div className="artifact-comment-actions">
          <Button kind="quiet" onMouseDown={(e) => e.preventDefault()} onClick={quoteFromSelection} title="Quote the words selected in the artifact" data-testid="artifact-comment-quote">
            <Icon name="comment" />Quote selection
          </Button>
          <span className="spacer" />
          <Button kind="quiet" disabled={!text.trim() || !!busy} onClick={() => add()} data-testid="artifact-comment-add">Comment</Button>
          <Button disabled={!text.trim() || !!busy} onClick={() => add("coordinator")} data-testid="artifact-comment-send">Send to {coordinator}</Button>
          {workerLive && <Button disabled={!text.trim() || !!busy} onClick={() => add("worker")} data-testid="artifact-comment-send-worker">Send to its {l.role("worker")}</Button>}
        </div>
      </div>
      {error && <div className="artifact-view-error" role="alert">{error}</div>}
      {loaded && !list.length && <p className="faint artifact-comments-empty">No comments yet.</p>}
      <ul className="artifact-comment-list">
        {list.map((c) => {
          const by = makerOf(c.author, tasks, l.Role("coordinator")).label;
          const resolver = c.resolved_by ? makerOf(c.resolved_by, tasks, l.Role("coordinator")).label : null;
          const sentTo = c.sent_to ? (c.sent_to === "coordinator" ? l.Role("coordinator") : makerOf(c.sent_to, tasks).label) : null;
          return (
            <li key={c.id} className={"artifact-comment " + c.state} data-testid="artifact-comment" data-state={c.state}>
              <div className="artifact-comment-head">
                <span>{by}</span>
                <span className="faint">{ago(c.created_at)}</span>
                {c.version !== version && <span className="faint">on version {c.version}</span>}
                <span className="spacer" />
                <span className={"artifact-comment-state " + c.state}>
                  {c.state === "resolved" ? "Resolved" : c.state === "sent" ? `Sent to ${sentTo}` : "Not sent"}
                </span>
              </div>
              {c.anchor && <blockquote className="artifact-comment-quote"><span>{c.anchor.quote}</span></blockquote>}
              <p className="artifact-comment-body">{c.body}</p>
              {c.state === "resolved" && (
                <p className="artifact-comment-resolution" data-testid="artifact-comment-resolution">
                  {resolver}{c.resolve_note ? `: ${c.resolve_note}` : " resolved it."}
                </p>
              )}
              <div className="artifact-comment-actions">
                {c.state === "open" && <Button kind="quiet" disabled={!!busy} onClick={() => run(c.id, () => deliver(c, "coordinator"))}>Send to {coordinator}</Button>}
                {c.state === "open" && workerLive && <Button kind="quiet" disabled={!!busy} onClick={() => run(c.id, () => deliver(c, "worker"))}>Send to its {l.role("worker")}</Button>}
                {c.state !== "resolved"
                  ? <Button kind="quiet" disabled={!!busy} onClick={() => run(c.id, () => api.resolveComment(pid, a.id, c.id))} data-testid="artifact-comment-resolve">Resolve</Button>
                  : <Button kind="quiet" disabled={!!busy} onClick={() => run(c.id, () => api.reopenComment(pid, a.id, c.id))}>Reopen</Button>}
              </div>
            </li>
          );
        })}
      </ul>
    </section>
  );
}
