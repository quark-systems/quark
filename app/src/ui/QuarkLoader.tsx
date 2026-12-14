// The Quark loading screen: the mark's outline tracing itself while three quarks orbit it, under a
// line that changes every few seconds. The same art as the page the Cluster gateway shows while a
// Cluster wakes (deploy/k8s/services/workspace-gateway, wakingHTML), so waiting looks one way
// everywhere. `compact` is the small one for a screen's empty state.
import { useEffect, useState } from "react";

const FRAME = "M60 12 H36 Q12 12 12 36 V64 Q12 88 36 88 H64 Q88 88 88 64 V40";

/** The lines a wake cycles through; the last one stays. */
export const WAKING_LINES = ["Gathering your quarks…", "Binding the gluons…", "Restoring your projects…", "Waking the coordinators…", "Warming up the agents…", "Almost there…"];

export function QuarkLoader({ title, lines, note, compact = false, overlay = false }: {
  title: string; lines?: string[]; note?: string; compact?: boolean; overlay?: boolean;
}) {
  const [i, setI] = useState(0);
  useEffect(() => {
    if (!lines || lines.length < 2) return;
    const t = setInterval(() => setI((n) => Math.min(n + 1, lines.length - 1)), 2600);
    return () => clearInterval(t);
  }, [lines]);
  return (
    <div className={"quark-loader" + (compact ? " compact" : "") + (overlay ? " overlay" : "")} role="status" data-testid="quark-loader">
      <div className="ql-stage" aria-hidden="true">
        <div className="ql-orbit"><span className="ql-q r" /></div>
        <div className="ql-orbit b"><span className="ql-q g" /></div>
        <div className="ql-orbit c"><span className="ql-q bl" /></div>
        <svg className="ql-mark" viewBox="0 0 100 100">
          <path className="ql-base" d={FRAME} />
          <path className="ql-frame" pathLength={100} d={FRAME} />
          <circle className="ql-dot" cx="40" cy="60" r="11" />
          <circle className="ql-dot two" cx="80" cy="20" r="13" />
        </svg>
      </div>
      <div className="ql-title">{title}</div>
      {lines && lines.length > 0 && <div className="ql-line" key={i}>{lines[i]}</div>}
      {!compact && <div className="ql-bar"><i /></div>}
      {note && <div className="ql-note">{note}</div>}
    </div>
  );
}

/** Before the daemon answers: the small loader, worded for where Quark runs. */
export function WaitingForQuark({ cluster }: { cluster: boolean }) {
  return <QuarkLoader compact title={cluster ? "Connecting to your Quark Cluster…" : "Waiting for the daemon…"} />;
}
