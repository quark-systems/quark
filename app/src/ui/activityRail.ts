// The rail beside an activity log: a main lane for the coordinator and the people, and one lane
// per worker that branches off where it was started and rejoins where it finished. Pure layout,
// so the log can draw it with plain positioned lines.

/** One row's part of the rail. Lane 0 is the main lane. */
export interface RailRow {
  /** The lane the row's dot sits on. */
  lane: number;
  /** Vertical lines through this row: from the row's top or its dot, to its bottom or its dot. */
  segs: { lane: number; from: "top" | "dot"; to: "bottom" | "dot" }[];
  /** A worker lane branching off the main lane at this row's dot, or rejoining it. */
  link?: { lane: number; kind: "fork" | "merge" };
}

/** What the rail needs to know about a row. */
export interface RailInput {
  /** The worker this row belongs to, if it is a worker's own. */
  worker?: string | null;
  /** The worker a main-lane row started. */
  starts?: string | null;
  /** The row is the worker's last: it finished, failed or was stopped. */
  ends?: boolean;
}

/** Worker lanes after the main one; more workers at once share the last lane. */
export const WORKER_LANES = 3;

/** The rail for `rows`, oldest first. */
export function railFor(rows: RailInput[]): { rows: RailRow[]; lanes: number } {
  const n = rows.length;
  // Each worker's last row in this window: where its lane ends.
  const last = new Map<string, number>();
  rows.forEach((r, i) => {
    if (r.worker) last.set(r.worker, i);
    if (r.starts && !last.has(r.starts)) last.set(r.starts, i);
  });
  const active = new Map<string, number>();
  const used = () => new Set(active.values());
  const take = () => {
    const u = used();
    for (let l = 1; l <= WORKER_LANES; l++) if (!u.has(l)) return l;
    return WORKER_LANES;
  };
  let lanes = 1;
  const out: RailRow[] = rows.map((r, i) => {
    const segs: RailRow["segs"] = [{ lane: 0, from: i > 0 ? "top" : "dot", to: i < n - 1 ? "bottom" : "dot" }];
    let lane = 0;
    let link: RailRow["link"];
    // Lanes already running above this row pass through, unless their worker ends here.
    const ending = r.worker && r.ends ? r.worker : null;
    for (const [w, l] of active) {
      if (w === r.worker) continue;
      segs.push({ lane: l, from: "top", to: "bottom" });
    }
    if (r.starts && !active.has(r.starts)) {
      const l = take();
      active.set(r.starts, l);
      link = { lane: l, kind: "fork" };
      if ((last.get(r.starts) ?? i) > i) segs.push({ lane: l, from: "dot", to: "bottom" });
    } else if (r.worker) {
      const had = active.get(r.worker);
      lane = had ?? take();
      active.set(r.worker, lane);
      const done = ending === r.worker;
      segs.push({ lane, from: "top", to: done ? "dot" : "bottom" });
      if (done) link = { lane, kind: "merge" };
    }
    if (ending) active.delete(ending);
    for (const s of segs) lanes = Math.max(lanes, s.lane + 1);
    if (link) lanes = Math.max(lanes, link.lane + 1);
    return { lane, segs, link };
  });
  return { rows: out, lanes };
}
