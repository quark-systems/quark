// An artifact's body with its comment threads in the margin (the live-threads design): select words
// (a Comment chip appears) or press Comment and click an element to pin it, write, press Comment.
// Cards sit level with their spots; spots are painted in the artifact (blue while Quark rewrites
// them, green for what a new version changed, fading once seen). Documents, code and tables are
// in the app's own DOM; pages run on the sandbox's origin, where quarkd's picker script reports
// selections, pins and where each spot is, by postMessage.
import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { Artifact, ArtifactComment, CommentAnchor } from "../../api";
import { anchorFor } from "../../artifacts";
import { changedText, elementPath, isRunning, numberThreads } from "../../commentThreads";
import { Button, cx } from "../../ui";
import { CommentMargin, type Draft } from "./CommentMargin";
import { paint, PAINT_GROUPS, rangeFor, rangesOf } from "./anchorDom";

/** How long a change stays marked after it lands. */
const FRESH_MS = 8000;
/** Below this width the threads stack under the artifact instead of sitting beside it. */
const WIDE = 720;

type Tip = { anchor: CommentAnchor; x: number; y: number; top: number | null };

export function Threaded({ artifact: a, n, page, show, onShow, threads, bodyRef, render }: {
  artifact: Artifact;
  /** The version on screen. */
  n: number;
  /** The body is a page in the sandbox's frame. */
  page: boolean;
  show: boolean;
  onShow: () => void;
  threads: ArtifactComment[];
  bodyRef: React.RefObject<HTMLDivElement>;
  render: (onFrame: (f: HTMLIFrameElement | null) => void) => React.ReactNode;
}) {
  const mainRef = useRef<HTMLDivElement>(null);
  const [frame, setFrame] = useState<HTMLIFrameElement | null>(null);
  const [wide, setWide] = useState(true);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [pinMode, setPinMode] = useState(false);
  const [tip, setTip] = useState<Tip | null>(null);
  const [tops, setTops] = useState<Map<string, number | null>>(new Map());
  const [fresh, setFresh] = useState<Set<string>>(new Set());
  const numbers = useMemo(() => numberThreads(threads), [threads]);
  const open = useMemo(() => threads.filter((c) => c.state !== "resolved"), [threads]);
  const positioned = show && wide;

  // Width decides beside or under.
  useLayoutEffect(() => {
    const el = mainRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => setWide(el.clientWidth >= WIDE));
    ro.observe(el);
    setWide(el.clientWidth >= WIDE);
    return () => ro.disconnect();
  }, []);

  // A thread whose change just landed is marked for a while.
  const lastEdit = useRef<Map<string, number | null | undefined> | null>(null);
  useEffect(() => {
    const before = lastEdit.current;
    lastEdit.current = new Map(threads.map((c) => [c.id, c.edit_version]));
    if (!before) return;
    const landed = threads.filter((c) => c.edit_version && before.has(c.id) && before.get(c.id) !== c.edit_version).map((c) => c.id);
    if (!landed.length) return;
    setFresh((f) => new Set([...f, ...landed]));
    const t = setTimeout(() => setFresh((f) => new Set([...f].filter((id) => !landed.includes(id)))), FRESH_MS);
    return () => clearTimeout(t);
  }, [threads]);

  const cardsTop = useCallback(() => mainRef.current?.querySelector(".comment-margin-cards")?.getBoundingClientRect().top ?? 0, []);

  // Documents: find each spot, paint it, and say where it is.
  const measure = useCallback(() => {
    const body = bodyRef.current;
    if (!body || page) return;
    const base = cardsTop();
    const next = new Map<string, number | null>();
    const groups: Record<string, Range[]> = Object.fromEntries(PAINT_GROUPS.map((g) => [g, [] as Range[]]));
    if (show) {
      for (const c of open) {
        if (!c.anchor?.quote) continue;
        const r = rangeFor(body, c.anchor);
        if (!r) { next.set(c.id, null); continue; }
        next.set(c.id, r.getBoundingClientRect().top - base);
        groups[isRunning(c) ? "qc-busy" : "qc-open"].push(r);
        if (c.id === selected) groups["qc-selected"].push(r);
      }
      for (const c of threads) if (fresh.has(c.id)) groups["qc-changed"].push(...rangesOf(body, changedText(c)));
    }
    paint(groups);
    setTops((prev) => (same(prev, next) ? prev : next));
  }, [bodyRef, page, show, open, threads, selected, fresh, cardsTop]);

  const frameReq = useRef(0);
  const schedule = useCallback(() => {
    cancelAnimationFrame(frameReq.current);
    frameReq.current = requestAnimationFrame(measure);
  }, [measure]);
  useLayoutEffect(() => { measure(); }, [measure, n, wide, draft]);
  useEffect(() => {
    const body = bodyRef.current;
    if (!body || page) return;
    const mo = new MutationObserver(schedule);
    mo.observe(body, { childList: true, subtree: true, characterData: true });
    const ro = typeof ResizeObserver !== "undefined" ? new ResizeObserver(schedule) : null;
    ro?.observe(body);
    window.addEventListener("resize", schedule);
    return () => { mo.disconnect(); ro?.disconnect(); window.removeEventListener("resize", schedule); };
  }, [bodyRef, page, schedule]);
  useEffect(() => () => paint(Object.fromEntries(PAINT_GROUPS.map((g) => [g, []]))), []);

  // Pages: the picker script in the frame does the finding and painting.
  const postFrame = useCallback((m: Record<string, unknown>) => frame?.contentWindow?.postMessage({ quark: "app", ...m }, "*"), [frame]);
  const sendMarks = useCallback(() => {
    if (!page) return;
    postFrame({
      type: "marks",
      marks: show ? open.filter((c) => c.anchor?.quote).map((c) => ({
        n: numbers.get(c.id), quote: c.anchor!.quote, prefix: c.anchor!.prefix ?? null, suffix: c.anchor!.suffix ?? null,
        element: c.anchor!.element ?? null, state: isRunning(c) ? "busy" : fresh.has(c.id) ? "changed" : "open",
      })) : [],
    });
  }, [page, postFrame, show, open, numbers, fresh]);
  useEffect(() => { sendMarks(); }, [sendMarks]);
  useEffect(() => { if (page) postFrame({ type: "pin-mode", on: pinMode }); }, [page, pinMode, postFrame]);
  useEffect(() => {
    if (!page || !frame) return;
    const onMsg = (e: MessageEvent) => {
      if (e.source !== frame.contentWindow || e.data?.quark !== "picker") return;
      const d = e.data as { type: string; top?: number; bottom?: number; left?: number; anchor?: CommentAnchor; tops?: Record<string, number | null> };
      const f = frame.getBoundingClientRect();
      const inMargin = (t: number | undefined) => (t == null ? null : f.top + t - cardsTop());
      if (d.type === "ready") { sendMarks(); postFrame({ type: "pin-mode", on: pinMode }); }
      else if (d.type === "select" && d.anchor) setTip({ anchor: d.anchor, x: f.left + (d.left ?? 0), y: f.top + (d.bottom ?? 0) + 6, top: inMargin(d.top) });
      else if (d.type === "unselect") setTip(null);
      else if (d.type === "pin" && d.anchor) { setPinMode(false); startDraft(d.anchor, inMargin(d.top)); }
      else if (d.type === "escape") setPinMode(false);
      else if (d.type === "rects" && d.tops) {
        const next = new Map<string, number | null>();
        for (const c of open) {
          const t = d.tops[String(numbers.get(c.id))];
          if (c.anchor?.quote) next.set(c.id, t == null ? null : inMargin(t));
        }
        setTops((prev) => (same(prev, next) ? prev : next));
      }
    };
    window.addEventListener("message", onMsg);
    return () => window.removeEventListener("message", onMsg);
  }, [page, frame, open, numbers, pinMode, sendMarks, postFrame, cardsTop]); // eslint-disable-line react-hooks/exhaustive-deps

  const startDraft = (anchor: CommentAnchor | null, top: number | null) => {
    onShow();
    setTip(null);
    setDraft({ anchor, top });
    window.getSelection()?.removeAllRanges();
    if (page) postFrame({ type: "clear-selection" });
  };

  // Documents: selected words get a Comment chip (mouse or keyboard); in pin mode a click pins the element.
  useEffect(() => {
    if (page) return;
    let t = 0;
    const check = () => {
      const body = bodyRef.current, sel = window.getSelection();
      if (pinMode || !body || !sel || sel.isCollapsed || !sel.rangeCount || !body.contains(sel.anchorNode)) { setTip(null); return; }
      const anchor = anchorFor(body.innerText || body.textContent || "", sel.toString());
      if (!anchor) { setTip(null); return; }
      const r = sel.getRangeAt(0).getBoundingClientRect();
      setTip({ anchor, x: r.left, y: r.bottom + 6, top: r.top - cardsTop() });
    };
    const onChange = () => { clearTimeout(t); t = window.setTimeout(check, 120); };
    document.addEventListener("selectionchange", onChange);
    return () => { clearTimeout(t); document.removeEventListener("selectionchange", onChange); };
  }, [page, pinMode, bodyRef, cardsTop]);
  const hover = useRef<Element | null>(null);
  const onMouseOver = (e: React.MouseEvent) => {
    if (!pinMode || page) return;
    hover.current?.removeAttribute("data-pin-hover");
    const el = e.target as Element;
    hover.current = el !== bodyRef.current ? el : null;
    hover.current?.setAttribute("data-pin-hover", "");
  };
  const onClickCapture = (e: React.MouseEvent) => {
    if (!pinMode || page) return;
    e.preventDefault();
    e.stopPropagation();
    const body = bodyRef.current, el = e.target as Element;
    hover.current?.removeAttribute("data-pin-hover");
    setPinMode(false);
    if (!body || el === body || !body.contains(el)) return;
    const quote = ((el as HTMLElement).innerText || el.textContent || el.tagName.toLowerCase()).replace(/\s+/g, " ").trim().slice(0, 300);
    startDraft({ quote, element: elementPath(el, body) }, el.getBoundingClientRect().top - cardsTop());
  };
  useEffect(() => {
    if (!pinMode) { hover.current?.removeAttribute("data-pin-hover"); return; }
    const esc = (e: KeyboardEvent) => { if (e.key === "Escape") setPinMode(false); };
    window.addEventListener("keydown", esc);
    return () => window.removeEventListener("keydown", esc);
  }, [pinMode]);
  // A tip belongs to the spot it was made at; scrolling leaves it behind.
  useEffect(() => {
    if (!tip) return;
    const drop = () => setTip(null);
    const el = mainRef.current;
    el?.addEventListener("scroll", drop);
    return () => el?.removeEventListener("scroll", drop);
  }, [tip]);

  const comment = () => {
    if (tip) { startDraft(tip.anchor, tip.top); return; }
    setPinMode(!pinMode);
  };

  return (
    <div className={cx("artifact-view-main threaded", page ? "page" : "doc", positioned ? "wide" : "narrow", show && "with-threads")} ref={mainRef}>
      <div className="threaded-bar">
        <Button kind={pinMode ? "primary" : "secondary"} onMouseDown={(e) => e.preventDefault()} onClick={comment} data-testid="thread-start"
          title="Select words first, or press Comment and click an element">
          {pinMode ? "Click an element · Esc to leave" : "Comment"}
        </Button>
        {pinMode && <Button kind="quiet" onClick={() => { setPinMode(false); startDraft(null, null); }} data-testid="thread-whole">On the whole artifact</Button>}
      </div>
      <div className={cx("artifact-view-body", pinMode && "pinning")} ref={bodyRef} onMouseOver={onMouseOver} onClickCapture={onClickCapture}
        data-testid="artifact-body">
        {render(setFrame)}
      </div>
      {show && (
        <CommentMargin artifact={a} version={n} threads={threads} numbers={numbers} tops={tops} positioned={positioned}
          draft={draft} onDraftDone={() => setDraft(null)} selected={selected} onSelect={setSelected} />
      )}
      {tip && (
        <button type="button" className="thread-tip" style={{ left: tip.x, top: tip.y }} onMouseDown={(e) => e.preventDefault()}
          onClick={() => startDraft(tip.anchor, tip.top)} data-testid="thread-tip">Comment</button>
      )}
    </div>
  );
}

function same(a: Map<string, number | null>, b: Map<string, number | null>): boolean {
  if (a.size !== b.size) return false;
  for (const [k, v] of b) {
    const w = a.get(k);
    if (w === undefined || (v === null) !== (w === null) || (v !== null && w !== null && Math.abs(v - w) > 0.5)) return false;
  }
  return true;
}
